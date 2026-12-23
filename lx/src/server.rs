use std::{
   fmt,
   fs::File,
   io::{self, Write},
   net::{SocketAddr, TcpListener},
   path::PathBuf,
   sync::{
      Arc, LazyLock, Mutex,
      mpsc::{self, RecvTimeoutError},
   },
   thread,
   time::{Duration, Instant},
};

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use log::{debug, error, info, trace, warn};
use miette::Diagnostic;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher as _};
use serde::Serialize;
use tiny_http::{Header, Method, Request, Response, ResponseBox};
use url::Url;

use crate::{
   VERSION,
   build::{self, build},
   canonicalized::Canonicalized,
   data::config::{self, Config},
   diagnostics::{self, Context},
   path::SitePath,
};

const ASSETS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets");
const DEBOUNCE: Duration = Duration::from_millis(250);

static ROOT_URL: LazyLock<Url> =
   LazyLock::new(|| Url::parse("http://localhost").expect("valid base URL"));

pub fn serve(site_dir: Utf8PathBuf, port: Option<u16>) -> Result<(), Box<Error>> {
   let site_dir = Canonicalized::try_from(site_dir).map_err(Error::from)?;
   trace!("Building in {site_dir:?}");

   let config = Config::in_dir(&site_dir).map_err(Error::from)?;
   trace!("Computed config: {config:?}");

   let output = config.data().output.clone();

   // TODO: consider how to loop on rebuild and changes and *not serve* until there has
   // been a successful build.
   let first_build = build(&site_dir, config, build::Mode::Serve, None);
   if let Err(e) = first_build {
      eprint!("{}", diagnostics::render(e, Context::tty()));
   }

   let port = port.unwrap_or(24747);
   let addr = SocketAddr::from(([0, 0, 0, 0], port));
   let server = Server::bind(output.clone(), Utf8PathBuf::from(ASSETS_DIR), addr)
      .map_err(Box::new)?;

   let bound_port = server.addr().port();
   let local_ip = local_ip_address::local_ip().expect("can always get my own IP address");
   info!(
      "→ Serving lx {VERSION}\n\tlocal: http://127.0.0.1:{bound_port}\n\tnetwork: http://{local_ip}:{bound_port}\n\tfrom {output}",
   );

   let site_dir = Arc::new(site_dir);
   let (change_tx, change_rx) = mpsc::channel::<Change>();
   let (watcher, events) = build_watcher(site_dir.as_ref()).map_err(Box::new)?;

   let dir_to_watch = Arc::clone(&site_dir);
   thread::spawn(move || {
      let _watcher = watcher;
      watch_in(dir_to_watch.as_ref(), events, change_tx);
   });

   let dir_to_rebuild = Arc::clone(&site_dir);
   let rebuild_bus = server.rebuild_bus();
   thread::spawn(move || {
      rebuild(dir_to_rebuild, change_rx, rebuild_bus);
   });

   server.run().map_err(Box::new)?;
   Ok(())
}

/// Event bus, effectively, for rebuild notifications.
///
/// Subscription pushes a sender onto the bus so that each notice can be pushed
/// to the corresponding receiver (using normal `mpsc` mechanics).
#[derive(Clone, Default)]
pub struct RebuildBus {
   /// One sender for each consumer, which locks and pushes itself onto the list
   /// of subscribers.
   senders: Arc<Mutex<Vec<mpsc::Sender<Rebuild>>>>,
}

pub struct Sent {
   pub successfully: usize,
   pub unsuccessfully_because: Vec<mpsc::SendError<Rebuild>>,
}

impl RebuildBus {
   fn subscribe(&self) -> mpsc::Receiver<Rebuild> {
      let (tx, rx) = mpsc::channel();
      self
         .senders
         .lock()
         .expect("rebuild sender lock poisoned")
         .push(tx);
      rx
   }

   pub fn send(&self, rebuild: Rebuild) -> Sent {
      let mut senders = self.senders.lock().expect("rebuild sender lock poisoned");
      let mut errors = Vec::new();
      senders.retain(|sender| match sender.send(rebuild.clone()) {
         Ok(()) => true,
         Err(error) => {
            errors.push(error);
            false
         }
      });
      Sent {
         successfully: senders.len(),
         unsuccessfully_because: errors,
      }
   }
}

pub struct Server {
   server: tiny_http::Server,
   addr: SocketAddr,
   output: Utf8PathBuf,
   assets_dir: Utf8PathBuf,
   rebuild_bus: RebuildBus,
}

impl Server {
   pub fn bind(
      output: Utf8PathBuf,
      assets_dir: Utf8PathBuf,
      addr: SocketAddr,
   ) -> Result<Self, Error> {
      let listener = TcpListener::bind(addr).map_err(|source| Error::BadAddress {
         value: addr,
         source,
      })?;
      let server =
         tiny_http::Server::from_listener(listener, None).map_err(|source| {
            Error::ServeStart {
               source: io::Error::other(source),
            }
         })?;
      let addr = server.server_addr().to_ip().unwrap_or(addr);

      Ok(Server {
         server,
         addr,
         output,
         assets_dir,
         rebuild_bus: RebuildBus::default(),
      })
   }

   pub fn addr(&self) -> SocketAddr {
      self.addr
   }

   pub fn rebuild_bus(&self) -> RebuildBus {
      self.rebuild_bus.clone()
   }

   pub fn run(&self) -> Result<(), Error> {
      for request in self.server.incoming_requests() {
         if let Err(error) = self.handle(request) {
            warn!("error handling request: {error}");
         }
      }
      Ok(())
   }

   #[allow(dead_code)]
   pub fn shutdown(&self) {
      self.server.unblock();
   }

   /// Handle requests using tiny_http's pattern, which is annoying but does the
   /// job well enough and is lightweight.
   ///
   /// What I mean by “annoying”: the approach is `request.respond(...)` and
   /// either logging or returning errors or successes for logging purposes
   /// separately, instead of having the return type itself be handled by a top-
   /// level router or such.
   fn handle(&self, request: Request) -> Result<(), Error> {
      if !matches!(request.method(), Method::Get | Method::Head) {
         let response = Response::from_string("Method Not Allowed").with_status_code(405);
         request.respond(response)?;
         return Ok(());
      }

      // Keep `url` around so we can skip allocating a new string per request,
      // rather than cloning its path and dropping it.
      let url = match ROOT_URL.join(request.url()) {
         Ok(url) => url,
         Err(err) => {
            request.respond(Response::empty(400))?;
            return Err(Error::from(err));
         }
      };
      let path = url.path();

      if path == "/live-reload" {
         event_stream(request, &self.rebuild_bus);
         return Ok(());
      }

      // Special-case handling for source maps.
      if let Some(after) = path.strip_prefix("/assets/src")
         && (after.is_empty() || after.starts_with('/'))
      {
         let root = self.assets_dir.join("src");
         return self.asset(request, &root, after.trim_start_matches('/'));
      }

      if let Some(after) = path.strip_prefix("/assets")
         && (after.is_empty() || after.starts_with('/'))
      {
         let root = self.assets_dir.join("dist");
         return self.asset(request, &root, after.trim_start_matches('/'));
      }

      let relative = path.trim_start_matches('/');
      let response = if is_safe_relative(relative) {
         let mut target = self.output.join(relative);
         if target.is_dir() {
            target.push("index.html");
         }
         response_for(&target, None, ServeKind::Output)
      } else {
         Response::empty(404).boxed()
      };

      request.respond(response)?;
      Ok(())
   }

   fn asset(
      &self,
      request: Request,
      root: &Utf8Path,
      relative: &str,
   ) -> Result<(), Error> {
      let response = if relative.is_empty() || !is_safe_relative(relative) {
         response_for(Utf8Path::new(""), None, ServeKind::Asset)
      } else {
         let target = root.join(relative);
         let content_type_override = match target.extension() {
            Some("map") => Some("application/json"),
            Some("ts" | "tsx" | "mts" | "cts") => Some("text/plain; charset=utf-8"),
            _ => None,
         };
         response_for(&target, content_type_override, ServeKind::Asset)
      };

      request.respond(response)?;
      Ok(())
   }
}

enum ServeKind {
   Asset,
   Output,
}

fn response_for(
   path: &Utf8Path,
   content_type_override: Option<&'static str>,
   kind: ServeKind,
) -> ResponseBox {
   let mut response = if path.is_file() {
      match File::open(path) {
         Ok(file) => {
            let content_type = content_type_override.unwrap_or_else(|| {
               path
                  .extension()
                  .map(content_type_for)
                  .unwrap_or("application/octet-stream")
            });
            Response::from_file(file)
               .boxed()
               .with_header(header("Content-Type", content_type))
         }
         Err(_) => Response::empty(404).boxed(),
      }
   } else {
      Response::empty(404).boxed()
   };

   if matches!(kind, ServeKind::Asset) {
      response = response
         .with_header(header("Cache-Control", "no-store"))
         .with_header(header("X-Content-Type-Options", "nosniff"));
   }

   response
}

fn header(name: &str, value: &str) -> Header {
   Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("valid HTTP header")
}

fn content_type_for(extension: &str) -> &'static str {
   match extension {
      "html" | "htm" => "text/html",
      "css" => "text/css",
      "js" | "mjs" => "text/javascript",
      "json" => "application/json",
      "svg" => "image/svg+xml",
      "xml" => "text/xml",
      "txt" => "text/plain",
      "png" => "image/png",
      "jpg" | "jpeg" => "image/jpeg",
      "gif" => "image/gif",
      "webp" => "image/webp",
      "ico" => "image/x-icon",
      "avif" => "image/avif",
      "woff" => "font/woff",
      "woff2" => "font/woff2",
      "ttf" => "font/ttf",
      "otf" => "font/otf",
      "wasm" => "application/wasm",
      "pdf" => "application/pdf",
      "ts" | "tsx" | "mts" | "cts" => "text/plain",
      "map" => "application/json",
      _ => "application/octet-stream",
   }
}

fn is_safe_relative(path: &str) -> bool {
   Utf8Path::new(path).components().all(|component| {
      matches!(component, Utf8Component::Normal(_) | Utf8Component::CurDir)
   })
}

fn event_stream(request: Request, rebuilds: &RebuildBus) {
   debug!("binding live-reload event stream");
   let rebuild_rx = rebuilds.subscribe();
   trace!("event stream subscribed to new receiver");
   let mut writer = request.into_writer();

   thread::spawn(move || {
      if writer
         .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\n\r\n",
         )
         .and_then(|()| writer.flush())
         .is_err()
      {
         return;
      }

      loop {
         let rebuild = match rebuild_rx.recv() {
            Ok(rebuild) => rebuild,
            Err(_) => {
               debug!("sender closed");
               break;
            }
         };

         let payload = match rebuild {
            Rebuild::Success {
               for_changes: rebuilt_for,
            } => {
               debug!("sending SSE reload message with paths:\n\t{rebuilt_for}");
               ChangePayload::Reload { rebuilt_for }
            }
            Rebuild::Failure { cause } => ChangePayload::Failure { cause },
         };

         let payload = serde_json::to_string(&payload)
            .unwrap_or_else(|e| panic!("Could not serialize payload: {e}"));
         let event = format!("data: {payload}\n\n");

         match writer
            .write_all(event.as_bytes())
            .and_then(|()| writer.flush())
         {
            Ok(()) => debug!("Successfully sent {payload}"),
            Err(reason) => {
               error!("Could not write SSE message: {reason}");
               break;
            }
         }
      }
   });
}

#[derive(Debug, Serialize)]
enum ChangePayload {
   Reload { rebuilt_for: RebuiltFor },
   Failure { cause: String },
}

#[derive(Debug, Clone)]
struct Change {
   pub paths: Vec<SitePath>,
}

impl fmt::Display for Change {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      f.write_str("paths:")?;
      match self.paths.len() {
         0 => f.write_str("No changed paths. That's really weird. 😕")?,
         1 => writeln!(f, "path: {}", self.paths[0])?,
         _ => {
            for path in &self.paths {
               writeln!(f, "\t{}", path)?;
            }
         }
      }

      Ok(())
   }
}

#[derive(Debug, Clone)]
pub enum Rebuild {
   Success { for_changes: RebuiltFor },
   Failure { cause: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct RebuiltFor {
   paths: Vec<SitePath>,
}

impl fmt::Display for RebuiltFor {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      let s = self
         .paths
         .iter()
         .map(|path| path.to_string())
         .collect::<Vec<_>>()
         .join("\n\t");

      f.write_str(&s)
   }
}

fn to_site_path(site_root: &Canonicalized, path: PathBuf) -> Result<SitePath, Error> {
   let path = Utf8PathBuf::try_from(path)?;
   SitePath::from_absolute(site_root.as_ref(), &path).map_err(Error::from)
}

fn build_watcher(
   input: &Canonicalized,
) -> Result<(RecommendedWatcher, mpsc::Receiver<notify::Result<Event>>), Error> {
   let (event_tx, event_rx) = mpsc::channel::<notify::Result<Event>>();
   let mut watcher = notify::recommended_watcher(move |result| {
      if let Err(error) = event_tx.send(result) {
         eprintln!("Could not send event.\nError:{error}");
      }
   })?;

   let paths = input
      .as_ref()
      .read_dir()
      .map_err(|source| Error::Io { source })?
      .filter_map(|entry| entry.ok().map(|entry| entry.path()))
      .map(|path| to_site_path(input, path))
      .collect::<Result<Vec<_>, _>>()?
      .into_iter()
      .filter(|path| !path.is_public())
      .collect::<Vec<_>>();

   for path in paths {
      let absolute = path.to_absolute(input.as_ref());
      debug!("Adding {path} to watched paths");
      watcher.watch(absolute.as_std_path(), RecursiveMode::Recursive)?;
   }

   Ok((watcher, event_rx))
}

fn watch_in(
   input: &Canonicalized,
   events: mpsc::Receiver<notify::Result<Event>>,
   change_tx: mpsc::Sender<Change>,
) {
   let mut pending: Vec<Event> = Vec::new();
   let mut deadline: Option<Instant> = None;

   loop {
      let next = match deadline {
         Some(deadline) => {
            let wait = deadline.saturating_duration_since(Instant::now());
            match events.recv_timeout(wait) {
               Ok(result) => Some(result),
               Err(RecvTimeoutError::Timeout) => None,
               Err(RecvTimeoutError::Disconnected) => break,
            }
         }
         None => match events.recv() {
            Ok(result) => Some(result),
            Err(_) => break,
         },
      };

      match next {
         Some(Ok(event)) => {
            trace!("watcher event: {event:#?}");
            if event.need_rescan()
               || event.kind.is_create()
               || event.kind.is_modify()
               || event.kind.is_remove()
            {
               pending.push(event);
               deadline = Some(Instant::now() + DEBOUNCE);
            }
         }
         Some(Err(error)) => {
            warn!("watcher error: {error}");
         }
         None => {
            deadline = None;
            if pending.is_empty() {
               continue;
            }

            let paths = pending
               .drain(..)
               .flat_map(|event| event.paths)
               .filter_map(|path| match to_site_path(input, path) {
                  Ok(path) => Some(path),
                  Err(error) => {
                     warn!("could not map watched path to site path: {error}");
                     None
                  }
               })
               .collect::<Vec<_>>();

            let change = Change { paths };
            debug!("changed: {change}");
            if change_tx.send(change).is_err() {
               break;
            }
         }
      }
   }
}

fn rebuild(
   site_dir: Arc<Canonicalized>,
   changes: mpsc::Receiver<Change>,
   rebuild_bus: RebuildBus,
) {
   while let Ok(change) = changes.recv() {
      let rebuilt_for = RebuiltFor {
         paths: change.paths,
      };
      trace!("rebuilding because of change to file(s):\n\t{rebuilt_for}");

      let rebuild = match build::build_from_config(&site_dir, build::Mode::Serve) {
         Ok(()) => {
            info!("rebuild completed");
            Rebuild::Success {
               for_changes: rebuilt_for,
            }
         }
         Err(error) => {
            let reports = rebuild_error_reports(error);
            let cause = diagnostics::render_reports(&reports, Context::Json);
            warn!(
               "rebuild failed:\n{}",
               diagnostics::render_reports(&reports, diagnostics::Context::tty())
            );
            Rebuild::Failure { cause }
         }
      };

      trace!("sending rebuild notification: {rebuild:?}");
      let sent = rebuild_bus.send(rebuild);
      if sent.unsuccessfully_because.is_empty() {
         trace!(
            "sent rebuild notification to {} open receivers",
            sent.successfully
         );
      } else {
         warn!(
            "delivered rebuild to {} receiver(s), {} failed",
            sent.successfully,
            sent.unsuccessfully_because.len()
         );
      }
   }
}

pub fn rebuild_error_reports(error: build::Error) -> Vec<miette::Report> {
   crate::diagnostics::IntoReports::into_reports(error)
}

#[derive(Debug, thiserror::Error, Diagnostic)]
pub enum Error {
   #[error("Build error")]
   Build {
      #[from]
      source: Box<build::Error>,
   },

   #[error(transparent)]
   Canonicalize(#[from] crate::canonicalized::InvalidDir),

   #[error("could not load site config")]
   Config {
      #[from]
      source: config::Error,
   },

   #[error("I/O error")]
   Io {
      #[from]
      source: io::Error,
   },

   #[error(transparent)]
   Url {
      #[from]
      source: url::ParseError,
   },

   #[error(transparent)]
   Path(#[from] crate::path::Error),

   #[error(transparent)]
   NonUtf8Path {
      #[from]
      source: camino::FromPathBufError,
   },

   #[error("Could not open socket on address: {value}")]
   BadAddress {
      value: SocketAddr,
      source: io::Error,
   },

   #[error("Could not start the site server")]
   ServeStart { source: io::Error },

   #[error("Building watcher")]
   Watcher {
      #[from]
      source: notify::Error,
   },
}

#[cfg(test)]
mod tests {
   use std::{
      collections::HashMap,
      io::{Read, Write},
      net::TcpStream,
      thread,
   };

   use super::*;
   use crate::path::SitePath;

   const TEST_ASSETS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/test-assets");
   const TEST_JS: &str = include_str!("../test-assets/dist/hello.js");
   const TEST_TS: &str = include_str!("../test-assets/src/hello.ts");
   const TEST_CSS: &str = include_str!("../test-assets/dist/style.css");

   struct HttpResponse {
      status: u16,
      headers: HashMap<String, String>,
      body: Vec<u8>,
   }

   impl HttpResponse {
      fn header(&self, name: &str) -> Option<&str> {
         self
            .headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
      }
   }

   struct TestServer {
      server: Arc<Server>,
      addr: SocketAddr,
      thread: Option<thread::JoinHandle<()>>,
   }

   impl TestServer {
      fn start(output: &Utf8PathBuf, assets_dir: &Utf8Path) -> Self {
         let server = Arc::new(
            Server::bind(
               output.clone(),
               assets_dir.to_owned(),
               "127.0.0.1:0".parse().expect("valid address"),
            )
            .expect("binds test server"),
         );
         let addr = server.addr();
         let thread_server = Arc::clone(&server);
         let thread = thread::spawn(move || {
            thread_server.run().expect("server runs");
         });

         TestServer {
            server,
            addr,
            thread: Some(thread),
         }
      }

      fn get(&self, path: &str) -> HttpResponse {
         let mut stream = TcpStream::connect(self.addr).expect("connects");
         write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.addr
         )
         .expect("writes request");
         let mut raw = Vec::new();
         stream.read_to_end(&mut raw).expect("reads response");
         parse_response(&raw)
      }
   }

   impl Drop for TestServer {
      fn drop(&mut self) {
         self.server.shutdown();
         if let Some(thread) = self.thread.take() {
            thread.join().expect("server thread joins");
         }
      }
   }

   fn parse_response(raw: &[u8]) -> HttpResponse {
      let split = raw
         .windows(4)
         .position(|window| window == b"\r\n\r\n")
         .expect("response has headers");
      let head = std::str::from_utf8(&raw[..split]).expect("headers are utf-8");
      let mut lines = head.split("\r\n");
      let status = lines
         .next()
         .expect("status line")
         .split_whitespace()
         .nth(1)
         .expect("status code present")
         .parse()
         .expect("numeric status code");

      let mut headers: HashMap<String, String> = HashMap::new();
      for line in lines {
         let (name, value) = line.split_once(':').expect("header has colon");
         let entry = headers.entry(name.trim().to_ascii_lowercase()).or_default();
         if !entry.is_empty() {
            entry.push_str(", ");
         }
         entry.push_str(value.trim());
      }

      HttpResponse {
         status,
         headers,
         body: raw[split + 4..].to_vec(),
      }
   }

   #[test]
   fn serves_assets_with_inferred_mime_types() {
      let server = TestServer::start(
         &Utf8PathBuf::from("/unused"),
         Utf8Path::new(TEST_ASSETS_DIR),
      );

      let js_response = server.get("/assets/hello.js");

      assert_eq!(js_response.status, 200);
      assert_eq!(js_response.header("content-type"), Some("text/javascript"));
      assert_eq!(js_response.header("cache-control"), Some("no-store"));
      assert_eq!(
         js_response.header("x-content-type-options"),
         Some("nosniff")
      );
      assert_eq!(js_response.body, TEST_JS.as_bytes());

      let css_response = server.get("/assets/style.css");

      assert_eq!(css_response.status, 200);
      assert_eq!(css_response.header("content-type"), Some("text/css"));
      assert_eq!(css_response.header("cache-control"), Some("no-store"));
      assert_eq!(
         css_response.header("x-content-type-options"),
         Some("nosniff")
      );
      assert_eq!(css_response.body, TEST_CSS.as_bytes());
   }

   #[test]
   fn serves_source_maps_and_their_sources() {
      let server = TestServer::start(
         &Utf8PathBuf::from("/unused"),
         Utf8Path::new(TEST_ASSETS_DIR),
      );

      let map_response = server.get("/assets/hello.js.map");

      assert_eq!(map_response.status, 200);
      assert_eq!(
         map_response.header("content-type"),
         Some("application/json")
      );
      assert_eq!(map_response.header("cache-control"), Some("no-store"));

      let ts_response = server.get("/assets/src/hello.ts");

      assert_eq!(ts_response.status, 200);
      assert_eq!(
         ts_response.header("content-type"),
         Some("text/plain; charset=utf-8")
      );
      assert_eq!(ts_response.body, TEST_TS.as_bytes());
   }

   #[test]
   fn missing_assets_keep_protective_headers() {
      let server = TestServer::start(
         &Utf8PathBuf::from("/unused"),
         Utf8Path::new(TEST_ASSETS_DIR),
      );

      let response = server.get("/assets/not-present.js");

      assert_eq!(response.status, 404);
      assert_eq!(response.header("cache-control"), Some("no-store"));
      assert_eq!(response.header("x-content-type-options"), Some("nosniff"));
   }

   #[test]
   fn serves_output_indexes_and_missing_files() {
      let output = Utf8PathBuf::from_path_buf(std::env::temp_dir())
         .expect("temp dir is utf-8")
         .join(format!("lx-server-test-{}", std::process::id()));
      std::fs::create_dir_all(output.join("nested")).expect("creates output dir");
      std::fs::write(output.join("index.html"), "root").expect("writes root index");
      std::fs::write(output.join("nested/index.html"), "nested")
         .expect("writes nested index");

      let server = TestServer::start(&output, Utf8Path::new(TEST_ASSETS_DIR));

      let root = server.get("/");
      assert_eq!(root.status, 200);
      assert_eq!(root.body, b"root");
      assert_eq!(root.header("content-type"), Some("text/html"));

      let nested = server.get("/nested/");
      assert_eq!(nested.status, 200);
      assert_eq!(nested.body, b"nested");

      let missing = server.get("/not-present");
      assert_eq!(missing.status, 404);

      std::fs::remove_dir_all(&output).expect("removes output dir");
   }

   fn read_until(stream: &mut TcpStream, delimiter: &[u8], mut buf: Vec<u8>) -> Vec<u8> {
      let mut chunk = [0_u8; 1024];
      while !buf
         .windows(delimiter.len())
         .any(|window| window == delimiter)
      {
         let read = stream.read(&mut chunk).expect("reads from server");
         assert_ne!(read, 0, "connection closed before delimiter");
         buf.extend_from_slice(&chunk[..read]);
      }
      buf
   }

   #[test]
   fn live_reload_sse_sends_reload_payload() {
      let server = TestServer::start(
         &Utf8PathBuf::from("/unused"),
         Utf8Path::new(TEST_ASSETS_DIR),
      );
      let mut stream = TcpStream::connect(server.addr).expect("connects");
      stream
         .set_read_timeout(Some(Duration::from_secs(5)))
         .expect("sets read timeout");
      write!(
         stream,
         "GET /live-reload HTTP/1.1\r\nHost: localhost\r\n\r\n"
      )
      .expect("writes request");

      let raw = read_until(&mut stream, b"\r\n\r\n", Vec::new());
      let header_end = raw
         .windows(4)
         .position(|window| window == b"\r\n\r\n")
         .expect("headers end");
      let head = std::str::from_utf8(&raw[..header_end]).expect("headers are utf-8");
      assert!(head.starts_with("HTTP/1.1 200 OK"));
      assert!(
         head
            .to_ascii_lowercase()
            .contains("content-type: text/event-stream")
      );
      assert!(
         head
            .to_ascii_lowercase()
            .contains("cache-control: no-store")
      );

      let path = SitePath::from_absolute(
         camino::Utf8Path::new("/site"),
         camino::Utf8Path::new("/site/public/index.html"),
      )
      .expect("path inside site");
      let outcome = server.server.rebuild_bus().send(Rebuild::Success {
         for_changes: RebuiltFor { paths: vec![path] },
      });
      assert_eq!(outcome.successfully, 1);
      assert!(outcome.unsuccessfully_because.is_empty());

      let body = read_until(&mut stream, b"\n\n", raw[header_end + 4..].to_vec());
      let event_end = body
         .windows(2)
         .position(|window| window == b"\n\n")
         .expect("event ends");
      let event = std::str::from_utf8(&body[..event_end]).expect("event is utf-8");
      assert_eq!(
         event,
         r#"data: {"Reload":{"rebuilt_for":{"paths":["public/index.html"]}}}"#
      );
   }

   #[test]
   fn live_reload_sse_sends_rebuild_failure() {
      let server = TestServer::start(
         &Utf8PathBuf::from("/unused"),
         Utf8Path::new(TEST_ASSETS_DIR),
      );
      let mut stream = TcpStream::connect(server.addr).expect("connects");
      stream
         .set_read_timeout(Some(Duration::from_secs(5)))
         .expect("sets read timeout");
      write!(
         stream,
         "GET /live-reload HTTP/1.1\r\nHost: localhost\r\n\r\n"
      )
      .expect("writes request");

      let raw = read_until(&mut stream, b"\r\n\r\n", Vec::new());
      let header_end = raw
         .windows(4)
         .position(|window| window == b"\r\n\r\n")
         .expect("headers end");
      let outcome = server.server.rebuild_bus().send(Rebuild::Failure {
         cause: "template failed".to_owned(),
      });
      assert_eq!(outcome.successfully, 1);
      assert!(outcome.unsuccessfully_because.is_empty());

      let body = read_until(&mut stream, b"\n\n", raw[header_end + 4..].to_vec());
      let event_end = body
         .windows(2)
         .position(|window| window == b"\n\n")
         .expect("event ends");
      let event = std::str::from_utf8(&body[..event_end]).expect("event is utf-8");
      assert_eq!(event, r#"data: {"Failure":{"cause":"template failed"}}"#);
   }
}
