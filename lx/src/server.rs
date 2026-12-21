use std::{
   ffi::OsStr, fmt, future::Future, io, net::SocketAddr, path::Path, pin::pin, sync::Arc,
   time::Duration,
};

use axum::{
   Router,
   extract::{
      Request, State, WebSocketUpgrade,
      ws::{Message, WebSocket},
   },
   http::{HeaderValue, header},
   middleware::{self, Next},
   response::Response,
   routing::{self},
};
use camino::{Utf8Path, Utf8PathBuf};
use futures::{
   SinkExt, StreamExt,
   future::{self, Either},
};
use log::{debug, error, info, trace, warn};
use miette::Diagnostic;
use notify::RecursiveMode;
use notify_debouncer_full::DebouncedEvent;
use serde::Serialize;
use tokio::{
   net::TcpListener,
   runtime::Runtime,
   sync::{
      broadcast::{
         self, Sender,
         error::{RecvError, SendError},
      },
      mpsc,
   },
   task::{self, JoinError},
};
use tower_http::services::{ServeDir, ServeFile};
use watchexec::error::CriticalError;

// Initially, just rebuild everything. This can get smarter later!
use crate::{
   build::{self, build},
   canonicalized::Canonicalized,
   data::config::{self, Config},
   diagnostics::{self, Context},
   path::SitePath,
};

const ASSETS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets");

/// Serve the site, blocking on the result (i.e., blocking forever until it is
/// killed by some kind of signal or failure).
pub fn serve(site_dir: Utf8PathBuf, port: Option<u16>) -> Result<(), Box<Error>> {
   // Instead of making `main` be `async` (regardless of whether it needs it, as
   // many operations do *not*), make *this* function handle it. An alternative
   // would be to do this same basic wrapping in `main` but only for this.
   let rt = Runtime::new().map_err(|e| Error::Io { source: e })?;

   // 1. Run an initial build.
   // 2. Create a watcher on the *input* directory, *not* the output directory.
   // 3. When the watcher signals a change, use that to trigger a new *build*, not a
   //    reload.
   // 4. When the build finishes, use *that* to trigger a reload.
   let site_dir = Canonicalized::try_from(site_dir).map_err(Error::from)?;
   trace!("Building in {site_dir:?}");

   // TODO: watch this separately?
   let config = Config::in_dir(&site_dir).map_err(Error::from)?;
   trace!("Computed config: {config:?}");

   // Pull this off for reference in `serve_in` so `config` can be moved into `build`.
   let serve_dir = config.data().output.clone();

   // TODO: consider how to loop on rebuild and changes and *not serve* until there has
   // been a successful build.
   let first_build = build(&site_dir, config, build::Mode::Serve, None);
   if let Err(e) = first_build {
      eprintln!("Initial build failed: {e:?}");
   }

   // I only need the tx side, since I am going to take advantage of the fact that
   // `broadcast::Sender` implements `Clone` to pass it around and get easy and convenient
   // access to local receivers with `tx.subscribe()`. I would *prefer* simply to pass an
   // owned receiver in each case, but Tokio has stupid bounds that make this not work
   // because they always want to share everything across threads.
   let (change_tx, _) = broadcast::channel(8);
   let (rebuild_tx, _) = broadcast::channel(8);

   // The clone/ownership dance for the output path here is necessary because Tokio has
   // annoying, silly bounds.
   let serve_handle = rt.spawn(serve_in(serve_dir, port, rebuild_tx.clone()));
   let watch_handle = rt.spawn(watch_in(site_dir.clone(), change_tx.clone()));
   let rebuild_handle =
      rt.spawn(rebuild(Arc::new(site_dir), change_tx, rebuild_tx.clone()));

   match rt.block_on(race_all([serve_handle, watch_handle, rebuild_handle])) {
      Ok(Ok(_)) => {
         trace!("block_on -> race_all exited with Ok(Ok()))");
         Ok(())
      }
      Ok(Err(reason)) => {
         trace!("block_on -> race_all exited with Ok(Err({reason:?})))");
         Err(reason)?
      }
      Err(join_error) => {
         trace!("block_on -> race_all exited with Err({join_error:?})");
         Err(Error::from(join_error))?
      }
   }
}

async fn rebuild(
   site_dir: Arc<Canonicalized>,
   change: Sender<Change>,
   rebuild_tx: Sender<Rebuild>,
) -> Result<(), Error> {
   let mut change = change.subscribe();
   loop {
      let rebuilt_for = match change.recv().await {
         // If the channel closed, do not keep listening for further changes.
         Err(RecvError::Closed) => break,

         // If there were *specific* changes sent, rebuild for those. (Presently this does
         // nothing, but in the future I may update it to do more granular rebuilds.)
         Ok(Change { paths }) => RebuiltFor::Paths(paths),

         // If the channel explicitly notifies that it lagged, that means some number of
         // changes were *missed*, which in turn means the file system saw changes that
         // did not make it here. Go ahead and rebuild, but acknowledging that there is no
         // way to do so granularly.
         Err(RecvError::Lagged(skipped)) => {
            error!("FS change notification: lost {skipped} messages");
            RebuiltFor::All
         }
      };

      // Skip the path iteration and allocation if it's not useful!
      trace!("rebuilding because of change to file(s):\n\t{rebuilt_for}");

      let site_dir = Arc::clone(&site_dir);

      let rebuild_task = task::spawn_blocking(move || {
         build::build_from_config(&site_dir, build::Mode::Serve)
      });

      let rebuild = match rebuild_task.await {
         Ok(build_result) => match build_result.map_err(Error::from) {
            Ok(()) => {
               info!("rebuild completed");
               Rebuild::Success {
                  for_changes: rebuilt_for,
               }
            }
            Err(err) => {
               let report = miette::Report::new(err);
               let cause = diagnostics::render_reports(
                  std::slice::from_ref(&report),
                  Context::Json,
               );
               warn!(
                  "rebuild failed:\n{}",
                  diagnostics::render_reports(
                     std::slice::from_ref(&report),
                     diagnostics::Context::tty()
                  )
               );
               Rebuild::Failure { cause }
            }
         },
         Err(join_err) => {
            warn!("rebuild task panicked: {join_err:#?}");
            Rebuild::Failure {
               cause: format!("rebuild task panicked: {join_err}"),
            }
         }
      };

      trace!("sending rebuild notification: {rebuild:?}");
      match rebuild_tx.send(rebuild) {
         Ok(recv_count) => {
            trace!("sent rebuild notification to {recv_count} open receivers");
         }
         Err(_rebuild) => {
            trace!("no open receiver, so rebuild notification ignored");
         }
      }
   }

   Ok(())
}

async fn serve_in(
   path: Utf8PathBuf,
   port: Option<u16>,
   state: Sender<Rebuild>,
) -> Result<(), Error> {
   let router = router_for(&path, state, ASSETS_DIR);

   let port = port.unwrap_or(24747);
   let addr = SocketAddr::from(([0, 0, 0, 0], port));
   let listener = TcpListener::bind(addr)
      .await
      .map_err(|e| Error::BadAddress {
         value: addr,
         source: e,
      })?;

   let local_ip = local_ip_address::local_ip().expect("can always get my own IP address");

   info!(
      "→ Serving\n\tlocal: http://127.0.0.1:{port}\n\tnetwork: http://{local_ip}:{port}\n\tfrom {path}",
   );

   axum::serve(listener, router)
      .await
      .map_err(|source| Error::ServeStart { source })
}

fn router_for(
   path: &Utf8Path,
   state: Sender<Rebuild>,
   asset_dir: impl AsRef<Path>,
) -> Router {
   let serve_dir = ServeDir::new(path).append_index_html_on_directories(true);
   Router::new()
      .route_service("/", ServeFile::new(path.join("index.html")))
      .route_service("/*asset", serve_dir)
      .merge(assets(asset_dir))
      .route("/live-reload", routing::get(websocket_upgrade))
      .with_state(state)
}

fn assets<S, P>(in_dir: P) -> Router<S>
where
   S: Clone + Send + Sync + 'static,
   P: AsRef<Path>,
{
   let assets_dir = in_dir.as_ref();

   // We want to resolve `assets/src` specifically, and then resolve anything else within
   // `assets/*` to `assets/dist`, so that source maps work.
   Router::<S>::new()
      .nest_service(
         "/assets/src",
         ServeDir::new(assets_dir.join("src")).append_index_html_on_directories(false),
      )
      .nest_service(
         "/assets",
         ServeDir::new(assets_dir.join("dist")).append_index_html_on_directories(false),
      )
      .layer(middleware::from_fn(async |req: Request, next: Next| {
         // Check whether this is a source map or a TypeScript file *before* executing the
         // next part of the middleware chain, because `next.run` moves `request`. We need
         // to handle the TS files because MIME type can guess “transport stream” instead
         // of TS. This is a naïve way to do the check (just the file extension!) but it
         // will get the job done.
         let content_type_override = match Path::new(req.uri().path())
            .extension()
            .and_then(OsStr::to_str)
         {
            Some("map") => Some("application/json"),
            Some("ts" | "tsx" | "mts" | "cts") => Some("text/plain; charset=utf-8"),
            _ => None,
         };

         let mut response = next.run(req).await;

         response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

         response.headers_mut().insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
         );

         if response.status().is_success()
            && let Some(content_type) = content_type_override
         {
            response
               .headers_mut()
               .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
         }

         response
      }))
}

async fn websocket_upgrade(
   extractor: WebSocketUpgrade,
   State(state): State<Sender<Rebuild>>,
) -> Response {
   debug!("binding websocket upgrade");
   extractor.on_upgrade(|socket| {
      debug!("upgrading the websocket");
      websocket(socket, state)
   })
}

async fn websocket(socket: WebSocket, rebuild_tx: Sender<Rebuild>) {
   let (mut ws_tx, mut ws_rx) = socket.split();

   let mut rebuild_rx = rebuild_tx.subscribe();
   trace!("websocket subscribed to new receiver");

   let reload = pin!(async {
      loop {
         match rebuild_rx.recv().await {
            Ok(rebuild) => match rebuild {
               Rebuild::Success {
                  for_changes: rebuilt_for,
               } => {
                  let rebuild_desc = match &rebuilt_for {
                     RebuiltFor::Paths(paths) => paths
                        .iter()
                        .map(|p| p.to_string())
                        .collect::<Vec<_>>()
                        .join("\n\t"),
                     RebuiltFor::All => "(all)".into(),
                  };

                  debug!(
                     "sending WebSocket reload message with paths:\n\t{rebuild_desc}"
                  );

                  let payload =
                     serde_json::to_string(&ChangePayload::Reload { rebuilt_for })
                        .unwrap_or_else(|e| panic!("Could not serialize payload: {e}"));

                  match ws_tx.send(Message::Text(payload)).await {
                     Ok(_) => debug!("Successfully sent {rebuild_desc}"),
                     Err(reason) => {
                        error!(
                           "Could not send WebSocket message:\n{}",
                           diagnostics::render(
                              miette::Report::msg(reason),
                              Context::tty()
                           )
                        )
                     }
                  }
               }
               Rebuild::Failure { cause } => {
                  todo!(
                     "send message about errors to client.\
                        Make it easy to notice and debug on either side!\
                        cause: {cause}"
                  )
               }
            },
            Err(_) => {
               debug!("sender closed");
               break;
            }
         }
      }
   });

   let close = pin!(async {
      while let Some(message) = ws_rx.next().await {
         match handle(message) {
            Ok(state) => debug!("{state}"),

            Err(error) => {
               debug!("WebSocket error:\n{error}");
               break;
            }
         }
      }
   });

   (reload, close).race().await;
}

fn handle(
   message_result: Result<Message, axum::Error>,
) -> Result<WebSocketState, Box<Error>> {
   debug!("Received {message_result:?} from WebSocket.");

   use Message::*;
   match message_result {
      Ok(message) => match message {
         Text(content) => Err(Error::from(WebSocketError::UnexpectedString(content)))?,

         Binary(content) => Err(Error::from(WebSocketError::UnexpectedBytes(content)))?,

         Ping(bytes) => {
            debug!("Ping with bytes: {bytes:?}");
            Ok(WebSocketState::Open)
         }

         Pong(bytes) => {
            debug!("Ping with bytes: {bytes:?}");
            Ok(WebSocketState::Open)
         }

         Close(maybe_frame) => {
            let message = WebSocketState::Closed {
               reason: maybe_frame.map(|frame| {
                  let desc = if !frame.reason.is_empty() {
                     format!("Reason: {};", frame.reason)
                  } else {
                     String::from("")
                  };

                  let code = format!("Code: {}", frame.code);
                  desc + &code
               }),
            };

            Ok(message)
         }
      },

      Err(source) => Err(Error::from(WebSocketError::Receive { source }))?,
   }
}

#[derive(Debug, Serialize)]
enum ChangePayload {
   Reload { rebuilt_for: RebuiltFor },
}

#[derive(Debug)]
enum WebSocketState {
   Open,
   Closed { reason: Option<String> },
}

impl fmt::Display for WebSocketState {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      use WebSocketState::*;
      match self {
         Open => write!(f, "WebSocket state: open"),
         Closed {
            reason: Some(reason),
         } => write!(f, "WebSocket state: closed. Cause:\n{reason}"),
         Closed { reason: None } => write!(f, "WebSocket state: closed."),
      }
   }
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
pub enum RebuiltFor {
   Paths(Vec<SitePath>),
   All,
}

impl fmt::Display for RebuiltFor {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      let s = match self {
         RebuiltFor::Paths(paths) => paths
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join("\n\t"),
         RebuiltFor::All => "(all)".into(),
      };

      write!(f, "{s}")
   }
}

async fn watch_in(input: Canonicalized, change_tx: Sender<Change>) -> Result<(), Error> {
   let (tx, mut rx) = mpsc::channel(8);

   // Doing this here means we will not drop the watcher until this function
   // ends, and the `while let` below will continue until there is an error (or
   // something else shuts down the whole system here!).
   let mut debouncer = notify_debouncer_full::new_debouncer(
      Duration::from_millis(250),
      /*tick_rate */ None,
      move |result| {
         if let Err(e) = tx.blocking_send(result) {
            eprintln!("Could not send event.\nError:{e}");
         }
      },
   )?;

   let to_site_path = |path| {
      let path = Utf8PathBuf::try_from(path)?;
      SitePath::from_absolute(input.as_ref(), &path).map_err(Error::from)
   };

   let paths = input
      .as_ref()
      .read_dir()
      .map_err(|source| Error::Io { source })?
      .filter_map(|p| p.ok().map(|p| p.path()))
      .map(to_site_path)
      .collect::<Result<Vec<_>, _>>()?
      .into_iter()
      .filter(|path| !path.is_public())
      .collect::<Vec<_>>();

   for path in paths {
      let absolute = path.to_absolute(input.as_ref());
      debug!("Adding {path} to watched paths");
      debouncer.watch(&absolute, RecursiveMode::Recursive)?;
   }

   while let Some(result) = rx.recv().await {
      // Might want to handle debounce errors without closing this?
      let paths = result
         .map_err(Error::DebounceErrors)?
         .into_iter()
         .inspect(|event| trace!("watcher event: {event:#?}"))
         .filter(|event| {
            event.need_rescan()
               || event.kind.is_create()
               || event.kind.is_modify()
               || event.kind.is_remove()
         })
         .flat_map(|DebouncedEvent { event, .. }| event.paths)
         .map(to_site_path)
         .collect::<Result<Vec<_>, _>>()?;

      let change = Change { paths };
      debug!("changed: {change}");
      if let Err(e) = change_tx.send(change) {
         eprintln!("Error sending out: {e:?}");
      }
   }

   Ok(())
}

#[derive(Debug, thiserror::Error, Diagnostic)]
pub enum Error {
   #[error("Build error")]
   Build {
      #[from]
      source: build::Error,
   },

   #[error(transparent)]
   Canonicalize(#[from] crate::canonicalized::InvalidDir),

   #[error("could not load site config")]
   Config {
      #[from]
      source: config::Error,
   },

   #[error("I/O error")]
   Io { source: io::Error },

   #[error(transparent)]
   Path(#[from] crate::path::Error),

   #[error(transparent)]
   NonUtf8Path {
      #[from]
      source: camino::FromPathBufError,
   },

   #[error("Error starting file watcher")]
   WatchStart {
      #[from]
      source: Box<CriticalError>,
   },

   #[error("Could not open socket on address: {value}")]
   BadAddress {
      value: SocketAddr,
      source: io::Error,
   },

   #[error("Could not start the site server")]
   ServeStart { source: io::Error },

   #[error("Runtime error")]
   Tokio {
      #[from]
      source: JoinError,
   },

   #[error("Building watcher")]
   Watcher {
      #[from]
      source: notify::Error,
   },

   #[error("could not debounce changes from the file system")]
   DebounceErrors(Vec<notify::Error>),

   #[error(transparent)]
   WebSocket(#[from] WebSocketError),

   #[error("Could not send rebuild notification")]
   Rebuild(#[from] SendError<Rebuild>),
}

#[derive(Debug, thiserror::Error)]
pub enum WebSocketError {
   #[error("Could not receive WebSocket message")]
   Receive { source: axum::Error },

   #[error("Unexpectedly received string WebSocket message with content:\n{0}")]
   UnexpectedString(String),

   #[error("Unexpectedly received binary WebSocket message with bytes:\n{0:?}")]
   UnexpectedBytes(Vec<u8>),
}

trait Race<T, U>: Sized {
   async fn race(self) -> Either<T, U>;
}

impl<A, B, F1, F2> Race<A, B> for (F1, F2)
where
   A: Sized,
   B: Sized,
   F1: Future<Output = A> + Unpin,
   F2: Future<Output = B> + Unpin,
{
   async fn race(self) -> Either<A, B> {
      race(self.0, self.1).await
   }
}

async fn race<A, B, F1, F2>(f1: F1, f2: F2) -> Either<A, B>
where
   F1: Future<Output = A> + Unpin,
   F2: Future<Output = B> + Unpin,
{
   match future::select(f1, f2).await {
      Either::Left((a, _f2)) => Either::Left(a),
      Either::Right((b, _f1)) => Either::Right(b),
   }
}

async fn race_all<F, I, T>(futures: I) -> T
where
   I: IntoIterator<Item = F>,
   F: Future<Output = T> + Unpin,
{
   future::select_all(futures).await.0
}

#[cfg(test)]
mod tests {
   use super::*;
   use axum::{
      body::{Body, to_bytes},
      http::{Request, StatusCode},
   };
   use tower::ServiceExt;

   const TEST_ASSETS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/test-assets");
   const TEST_JS: &str = include_str!("../test-assets/dist/hello.js");
   const TEST_TS: &str = include_str!("../test-assets/src/hello.ts");
   const TEST_CSS: &str = include_str!("../test-assets/dist/style.css");

   fn test_router() -> Router {
      let (state, _) = broadcast::channel(1);
      router_for(Utf8Path::new("/unused"), state, TEST_ASSETS_DIR)
   }

   async fn get_asset(path: &str) -> Response {
      test_router()
         .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
         .await
         .expect("asset router is infallible")
   }

   #[tokio::test]
   async fn serves_assets_with_inferred_mime_types() {
      let js_response = get_asset("/assets/hello.js").await;

      assert_eq!(
         js_response.headers()[header::CONTENT_TYPE],
         "text/javascript",
      );
      assert_eq!(js_response.headers()[header::CACHE_CONTROL], "no-store");
      assert_eq!(
         js_response.headers()[header::X_CONTENT_TYPE_OPTIONS],
         "nosniff"
      );

      let body = to_bytes(js_response.into_body(), usize::MAX)
         .await
         .expect("reads the asset");
      assert_eq!(&body[..], TEST_JS.as_bytes());

      let css_response = get_asset("/assets/style.css").await;

      assert_eq!(css_response.headers()[header::CONTENT_TYPE], "text/css",);
      assert_eq!(css_response.headers()[header::CACHE_CONTROL], "no-store");
      assert_eq!(
         css_response.headers()[header::X_CONTENT_TYPE_OPTIONS],
         "nosniff"
      );

      let body = to_bytes(css_response.into_body(), usize::MAX)
         .await
         .expect("reads the asset");
      assert_eq!(&body[..], TEST_CSS.as_bytes());
   }

   #[tokio::test]
   async fn serves_source_maps_and_their_sources() {
      let response = get_asset("/assets/hello.js.map").await;

      assert_eq!(response.status(), StatusCode::OK);
      assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
      assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");

      let response = get_asset("/assets/src/hello.ts").await;

      assert_eq!(response.status(), StatusCode::OK);
      assert_eq!(
         response.headers()[header::CONTENT_TYPE],
         "text/plain; charset=utf-8",
      );

      let body = to_bytes(response.into_body(), usize::MAX)
         .await
         .expect("reads the source map source");
      assert_eq!(&body[..], TEST_TS.as_bytes());
   }

   #[tokio::test]
   async fn missing_assets_keep_protective_headers() {
      let response = get_asset("/assets/not-present.js").await;

      assert_eq!(response.status(), StatusCode::NOT_FOUND);
      assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
      assert_eq!(
         response.headers()[header::X_CONTENT_TYPE_OPTIONS],
         "nosniff"
      );
   }
}
