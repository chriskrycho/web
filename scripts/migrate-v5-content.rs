---cargo
[package]
edition = "2024"

[dependencies]
pulldown-cmark = { version = "0.13", default-features = false }
serde_json = "1.0"
serde_yaml = "0.9"
---

use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};
use serde_yaml::{Mapping, Value};

fn main() -> Result<(), Box<dyn Error>> {
   let mut args = env::args().skip(1);
   let source_root = PathBuf::from(args.next().ok_or("missing source root")?);
   let target_root = PathBuf::from(args.next().ok_or("missing target root")?);
   let rel = PathBuf::from(args.next().ok_or("missing relative path")?);
   let explicit_target = args.next().map(PathBuf::from);
   let version = args.next().unwrap_or_else(|| "v5".to_owned());
   if args.next().is_some() {
      return Err("too many arguments".into());
   }
   let version = match version.as_str() {
      "v5" => Version::V5,
      "v4" => Version::V4,
      other => return Err(format!("unknown source version: {other}").into()),
   };
   let source = source_root.join(&rel);
   let text = fs::read_to_string(&source)?;

   let suffix = match version {
      Version::V5 => "from-v5",
      Version::V4 => "from-v4",
   };
   let conflict_marker = format!(".{suffix}");

   let is_conflict = match &explicit_target {
      Some(path) => path.to_string_lossy().contains(&conflict_marker),
      None => target_root.join(&rel).exists(),
   };

   if rel.extension().and_then(|ext| ext.to_str()) == Some("md") {
      let (raw_header, body) = match version {
         Version::V5 => {
            let (header, body) = split_front_matter(&text)?;
            (header.to_owned(), body.to_owned())
         }
         Version::V4 => split_v4_front_matter(&text)?,
      };
      let sanitized_header = sanitize_yaml_header(&raw_header);
      let original: Value = serde_yaml::from_str(&sanitized_header)?;
      let mut transformed = original.clone();
      let fallback_title = rel.file_stem().and_then(|s| s.to_str());
      match version {
         Version::V5 => transform_v5(&mut transformed, is_conflict, fallback_title),
         Version::V4 => transform_v4(&mut transformed, is_conflict, fallback_title),
      }
      let header = if transformed == original {
         sanitized_header
      } else {
         serde_yaml::to_string(&transformed)?
      };
      let body = match version {
         Version::V5 => transform_body(&body),
         Version::V4 => transform_v4_body(&body),
      };
      let mut output = String::from("---\n");
      output.push_str(&header);
      if !header.ends_with('\n') {
         output.push('\n');
      }
      output.push_str("---\n");
      output.push_str(&body);

      let target_rel = match explicit_target {
         Some(path) => path,
         None => {
            let mut target_rel = rel.clone();
            if target_root.join(&target_rel).exists() {
               target_rel = with_from(&target_rel, suffix);
            }
            target_rel
         }
      };
      let target = target_root.join(&target_rel);
      write_file(&target, &output)?;
      println!("{}", target_rel.display());
   } else if is_data_file(&rel, &source)? {
      let json: serde_json::Value = serde_json::from_str(&text)?;
      let mut value = serde_yaml::to_value(json)?;
      transform_v5(&mut value, false, None);
      let output = serde_yaml::to_string(&value)?;

      let target_rel = match explicit_target {
         Some(path) => path,
         None => {
            let parent = rel.parent().unwrap_or(Path::new(""));
            let mut target_rel = parent.join("_data.lx.yaml");
            if target_root.join(&target_rel).exists() {
               target_rel = parent.join(format!("_data.{suffix}.yaml"));
            }
            target_rel
         }
      };
      let target = target_root.join(&target_rel);
      write_file(&target, &output)?;
      println!("{}", target_rel.display());
   } else {
      return Err(format!("unsupported file: {}", rel.display()).into());
   }

   Ok(())
}

#[derive(Clone, Copy)]
enum Version {
   V4,
   V5,
}

fn sanitize_yaml_header(header: &str) -> String {
   let mut out = String::with_capacity(header.len());
   for line in header.split_inclusive('\n') {
      let has_newline = line.ends_with('\n');
      let content = line.strip_suffix('\n').unwrap_or(line);
      let mut cleaned = String::with_capacity(content.len() + 1);
      if content.trim().is_empty() {
         if has_newline {
            cleaned.push('\n');
         }
      } else {
         let indent_len = content
            .char_indices()
            .find(|(_, c)| !c.is_whitespace())
            .map(|(i, _)| i)
            .unwrap_or(content.len());
         if content[..indent_len].contains('\t') {
            cleaned.push_str(&content[..indent_len].replace('\t', "  "));
         } else {
            cleaned.push_str(&content[..indent_len]);
         }
         cleaned.push_str(&content[indent_len..]);
         if has_newline {
            cleaned.push('\n');
         }
      }
      out.push_str(&cleaned);
   }
   out
}

fn transform_body(body: &str) -> String {
   let mut out = String::with_capacity(body.len());
   let mut in_html_comment = false;
   for line in body.split_inclusive('\n') {
      if line.trim() == "> ---" {
         let newline = if line.ends_with('\n') { "\n" } else { "" };
         out.push_str("> ***");
         out.push_str(newline);
         continue;
      }
      let trimmed = line.trim();
      if in_html_comment && trimmed == "---" {
         let newline = if line.ends_with('\n') { "\n" } else { "" };
         out.push_str("***");
         out.push_str(newline);
         continue;
      }
      if trimmed.contains("<!--") {
         in_html_comment = true;
      }
      if trimmed.contains("-->") {
         in_html_comment = false;
      }
      if trimmed.starts_with("{%") && trimmed.ends_with("%}") {
         let inner = trimmed[2..trimmed.len() - 2].trim();
         let command = inner.split_whitespace().next().unwrap_or("");
         if matches!(
            command,
            "note"
               | "endnote"
               | "callout"
               | "endcallout"
               | "quote"
               | "endquote"
               | "include"
               | "from"
         ) {
            continue;
         }
      }
      let mut rest = line;
      while let Some(start) = rest.find("{%") {
         let Some(end_rel) = rest[start + 2..].find("%}") else {
            break;
         };
         let end = start + 2 + end_rel + 2;
         let inner = rest[start + 2..start + 2 + end_rel].trim();
         let command = inner.split_whitespace().next().unwrap_or("");
         if matches!(command, "copyright" | "localeDate") {
            out.push_str(&rest[..start]);
            rest = &rest[end..];
         } else {
            out.push_str(&rest[..end]);
            rest = &rest[end..];
         }
      }
      while let Some(start) = rest.find("{{") {
         let Some(end_rel) = rest[start + 2..].find("}}") else {
            break;
         };
         let end = start + 2 + end_rel + 2;
         let inner = rest[start + 2..start + 2 + end_rel].trim();
         if inner.starts_with("reply(") || inner.starts_with("contact(") {
            out.push_str(&rest[..start]);
            rest = &rest[end..];
         } else {
            out.push_str(&rest[..end]);
            rest = &rest[end..];
         }
      }
      out.push_str(rest);
   }
   out
}

fn transform_v4_body(body: &str) -> String {
   convert_indented_code_blocks(body)
}

fn convert_indented_code_blocks(body: &str) -> String {
   let mut ranges = Vec::new();
   for (event, range) in Parser::new_ext(body, Options::all()).into_offset_iter() {
      if let Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)) = event {
         let line_start = body[..range.start].rfind('\n').map_or(0, |i| i + 1);
         ranges.push((line_start, range.end));
      }
   }
   let mut out = body.to_owned();
   for (start, end) in ranges.into_iter().rev() {
      let indent_len = body[start..].chars().take_while(|c| *c == ' ').count();
      let prefix = " ".repeat(indent_len.saturating_sub(4));
      let block = &body[start..end];
      let mut dedented = String::new();
      for line in block.split_inclusive('\n') {
         let mut content = line;
         let mut removed = 0;
         while removed < indent_len && content.starts_with(' ') {
            content = &content[1..];
            removed += 1;
         }
         if !content.is_empty() || line.ends_with('\n') {
            dedented.push_str(&prefix);
         }
         dedented.push_str(content);
      }
      if !dedented.ends_with('\n') {
         dedented.push('\n');
      }
      let replacement = format!("{prefix}```\n{dedented}{prefix}```\n");
      out.replace_range(start..end, &replacement);
   }
   out
}

fn split_v4_front_matter(text: &str) -> Result<(String, String), Box<dyn Error>> {
   let first_end = text.find('\n').map(|i| i + 1).unwrap_or(text.len());
   let first_line = text[..first_end]
      .trim_end_matches('\n')
      .trim_end_matches('\r');
   if first_line.trim() == "---" {
      let mut offset = first_end;
      for line in text[first_end..].split_inclusive('\n') {
         let trimmed = line.trim_end_matches('\n').trim_end_matches('\r').trim();
         if trimmed == "---" || trimmed == "..." {
            let header = text[first_end..offset].to_owned();
            let body = text[offset + line.len()..].to_owned();
            return Ok((header, body));
         }
         offset += line.len();
      }
      return Err("v4 front matter is not closed".into());
   }
   if let Some(colon) = first_line.find(':') {
      let candidate = &first_line[..colon];
      if candidate
         .chars()
         .next()
         .is_some_and(|c| c.is_ascii_alphabetic())
         && candidate
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
      {
         let mut offset = 0;
         for line in text.split_inclusive('\n') {
            if line.trim().is_empty() {
               let header = text[..offset]
                  .trim_end_matches('\n')
                  .trim_end_matches('\r')
                  .to_owned();
               let body = format!("\n{}", &text[offset + line.len()..]);
               return Ok((header, body));
            }
            offset += line.len();
         }
         return Ok((text.trim_end().to_owned(), String::new()));
      }
   }
   Err("v4 metadata not found".into())
}

fn split_front_matter(text: &str) -> Result<(&str, &str), Box<dyn Error>> {
   let first_end = text
      .find('\n')
      .map(|i| i + 1)
      .ok_or("front matter is not closed")?;
   if text[..first_end]
      .trim_end_matches('\r')
      .trim_end_matches('\n')
      != "---"
   {
      return Err("missing opening front matter fence".into());
   }
   let mut offset = first_end;
   for line in text[first_end..].split_inclusive('\n') {
      let trimmed = line.trim_end_matches('\n').trim_end_matches('\r');
      if trimmed == "---" {
         let header = &text[first_end..offset];
         let body = &text[offset + line.len()..];
         return Ok((header, body));
      }
      offset += line.len();
   }
   Err("front matter is not closed".into())
}

fn is_data_file(rel: &Path, source: &Path) -> Result<bool, Box<dyn Error>> {
   let name = rel
      .file_name()
      .and_then(|n| n.to_str())
      .ok_or("invalid file name")?;
   if name.ends_with(".11tydata.json") {
      return Ok(true);
   }
   if rel.extension().and_then(|e| e.to_str()) == Some("json") {
      let stem = rel
         .file_stem()
         .and_then(|s| s.to_str())
         .ok_or("invalid file stem")?;
      let parent = source
         .parent()
         .and_then(|p| p.file_name())
         .and_then(|n| n.to_str());
      if parent == Some(stem) {
         return Ok(true);
      }
   }
   Ok(false)
}

fn with_from(path: &Path, suffix: &str) -> PathBuf {
   let parent = path.parent().unwrap_or(Path::new(""));
   let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
   let ext = path.extension().and_then(|e| e.to_str());
   let name = match ext {
      Some(ext) => format!("{stem}.{suffix}.{ext}"),
      None => format!("{stem}.{suffix}"),
   };
   parent.join(name)
}

fn write_file(path: &Path, contents: &str) -> Result<(), Box<dyn Error>> {
   if let Some(parent) = path.parent() {
      fs::create_dir_all(parent)?;
   }
   fs::write(path, contents)?;
   Ok(())
}

fn key(value: &str) -> Value {
   Value::String(value.to_owned())
}

fn transform_v5(value: &mut Value, is_conflict: bool, fallback_title: Option<&str>) {
   let Some(map) = value.as_mapping_mut() else {
      return;
   };

   if is_conflict {
      map.remove(key("permalink"));
   }

   let templated_permalink = map
      .get(key("permalink"))
      .and_then(Value::as_str)
      .is_some_and(|p| p.contains("{{") || p.contains("{%"));
   if templated_permalink {
      map.remove(key("permalink"));
   }

   if !map.contains_key(key("title"))
      && let Some(title) = fallback_title
   {
      map.insert(key("title"), Value::String(title.to_owned()));
   }

   for field in ["date", "started"] {
      if let Some(v) = map.get_mut(key(field)) {
         normalize_date_value(v);
      }
   }

   if let Some(mut updates) = map.remove(key("updates")) {
      normalize_updated_value(&mut updates);
      map.insert(key("updated"), updates);
   } else if let Some(updated) = map.get_mut(key("updated")) {
      normalize_updated_value(updated);
   }

   if let Some(image) = map.get_mut(key("image")) {
      normalize_image(image);
   }

   if let Some(book) = map.get_mut(key("book")) {
      if let Some(book) = book.as_mapping_mut() {
         if let Some(year) = book.get_mut(key("year")) {
            if let Some(s) = scalar_to_string(year) {
               *year = Value::String(s);
            }
         }
         if let Some(cover) = book.get_mut(key("cover")) {
            normalize_image(cover);
         }
         if let Some(review) = book.get_mut(key("review"))
            && let Some(review) = review.as_mapping_mut()
            && let Some(rating) = review.get_mut(key("rating"))
            && let Some(raw) = rating.as_str()
         {
            let mapped = match raw.to_ascii_lowercase().as_str() {
               "not recommended" => Some("Not recommended"),
               "recommended with qualifications" => {
                  Some("Recommended with qualifications")
               }
               "recommended" => Some("Recommended"),
               "required" => Some("Required"),
               _ => None,
            };
            if let Some(mapped) = mapped {
               *rating = Value::String(mapped.to_owned());
            }
         }
      }
   }

   if let Some(series) = map.get_mut(key("series")) {
      normalize_series(series);
      if let Some(series_map) = series.as_mapping()
         && !series_map.contains_key(key("part"))
      {
         map.remove(key("series"));
      }
   }

   if let Some(layout) = map.get_mut(key("layout"))
      && let Some(s) = layout.as_str()
   {
      let mapped = match s {
         "link-post.njk" => "post.jinja",
         "archives.njk" => "page.jinja",
         "topics.njk" | "topic.njk" => "page.jinja",
         other => match other.strip_suffix(".njk") {
            Some(stem) => {
               let value = format!("{stem}.jinja");
               *layout = Value::String(value);
               return;
            }
            None => return,
         },
      };
      *layout = Value::String(mapped.to_owned());
   }
}

fn take_key_value(map: &mut Mapping, names: &[&str]) -> Option<Value> {
   for name in names {
      if let Some(value) = map.remove(key(name)) {
         return Some(value);
      }
   }
   None
}

fn transform_v4(value: &mut Value, is_conflict: bool, fallback_title: Option<&str>) {
   let Some(map) = value.as_mapping_mut() else {
      return;
   };

   if is_conflict {
      map.remove(key("permalink"));
   }

   if let Some(title) = take_key_value(map, &["Title", "title"]) {
      map.insert(key("title"), title);
   } else if let Some(title) = fallback_title {
      map.insert(key("title"), Value::String(title.to_owned()));
   }

   if let Some(subtitle) = take_key_value(map, &["Subtitle", "subtitle"]) {
      map.insert(key("subtitle"), subtitle);
   }

   if let Some(summary) = take_key_value(map, &["Summary", "summary"]) {
      map.insert(key("summary"), summary);
   }

   if let Some(mut date) = take_key_value(map, &["Date", "date"]) {
      normalize_v4_date_value(&mut date);
      map.insert(key("date"), date);
   }

   if let Some(tags) = take_key_value(map, &["Tags", "tags"]) {
      map.insert(key("tags"), normalize_v4_tags(tags));
   }

   if let Some(link) = take_key_value(map, &["Link", "link"]) {
      map.insert(key("link"), link);
   }

   if let Some(mut image) = take_key_value(map, &["Image", "image"]) {
      normalize_image(&mut image);
      map.insert(key("image"), image);
   }

   let modified = take_key_value(map, &["Modified", "modified"]);
   let updated = take_key_value(map, &["Updated", "updated"]);
   if let Some(mut value) = modified.or(updated) {
      normalize_v4_date_value(&mut value);
      let mut update = Mapping::new();
      update.insert(key("at"), value);
      map.insert(
         key("updated"),
         Value::Sequence(vec![Value::Mapping(update)]),
      );
   }

   if let Some(series) = take_key_value(map, &["Series", "series"])
      && let Some(series) = transform_v4_series(series)
   {
      map.insert(key("series"), series);
   }
}

fn normalize_v4_tags(value: Value) -> Value {
   match value {
      Value::Sequence(items) => Value::Sequence(
         items
            .into_iter()
            .map(|item| match item {
               Value::String(_) => item,
               other => Value::String(
                  scalar_to_string(&other)
                     .unwrap_or_else(|| {
                        serde_yaml::to_string(&other)
                           .unwrap_or_default()
                           .trim()
                           .to_owned()
                     })
                     .to_owned(),
               ),
            })
            .collect(),
      ),
      Value::String(raw) => {
         let cleaned = raw.trim().trim_start_matches('[').trim_end_matches(']');
         Value::Sequence(
            cleaned
               .split(',')
               .map(|part| {
                  Value::String(
                     part.trim().trim_matches('"').trim_matches('\'').to_owned(),
                  )
               })
               .filter(|part| !part.as_str().unwrap_or("").is_empty())
               .collect(),
         )
      }
      _ => Value::Sequence(Vec::new()),
   }
}

fn transform_v4_series(value: Value) -> Option<Value> {
   let Value::Mapping(mut map) = value else {
      return None;
   };
   let title = take_key_value(&mut map, &["Title", "title", "Name", "name"]);
   let part = take_key_value(&mut map, &["Part", "part"])?;
   let part = match part {
      Value::Number(n) => n.as_u64().and_then(|v| u8::try_from(v).ok())?,
      Value::String(s) => s.trim().parse::<u8>().ok()?,
      _ => return None,
   };
   let mut out = Mapping::new();
   if let Some(title) = title {
      let title = match title {
         Value::String(s) => s,
         other => scalar_to_string(&other)?,
      };
      out.insert(key("name"), Value::String(title));
   }
   out.insert(key("part"), Value::Number(part.into()));
   Some(Value::Mapping(out))
}

fn normalize_v4_date_value(value: &mut Value) {
   if let Some(raw) = value.as_str()
      && let Some(normalized) = normalize_v4_date(raw)
   {
      *value = Value::String(normalized);
   }
}

fn normalize_v4_date(raw: &str) -> Option<String> {
   const MONTHS: [&str; 12] = [
      "January",
      "February",
      "March",
      "April",
      "May",
      "June",
      "July",
      "August",
      "September",
      "October",
      "November",
      "December",
   ];
   let trimmed = raw.trim();
   if trimmed.is_empty() {
      return None;
   }

   if trimmed
      .chars()
      .next()
      .is_some_and(|c| c.is_ascii_alphabetic())
   {
      let parts: Vec<&str> = trimmed.split_whitespace().collect();
      if parts.len() >= 3 {
         let month = MONTHS
            .iter()
            .position(|month| month.eq_ignore_ascii_case(parts[0]))?
            + 1;
         let day = parts[1].trim_end_matches(',').parse::<u32>().ok()?;
         let year = parts[2].parse::<i32>().ok()?;
         let parsed_time = match parts.get(3) {
            Some(time) => Some(parse_v4_time(time)?),
            None => None,
         };
         let (hour, minute, second) = parsed_time.unwrap_or((0, 0, 0));
         return Some(format!(
            "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"
         ));
      }
   }

   let mut parts = trimmed.split_whitespace();
   let date_part = parts.next()?;
   let time_part = parts.next().unwrap_or("00:00");
   let date_part = date_part.replace('.', "-");
   let dates: Vec<&str> = date_part.split('-').collect();
   if dates.len() != 3 {
      return None;
   }
   let year = dates[0].parse::<i32>().ok()?;
   let month = dates[1].parse::<u32>().ok()?;
   let day = dates[2].parse::<u32>().ok()?;
   let (hour, minute, second) = parse_v4_time(time_part)?;
   Some(format!(
      "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"
   ))
}

fn parse_v4_time(raw: &str) -> Option<(u32, u32, u32)> {
   let parts: Vec<&str> = raw.split(':').collect();
   if parts.len() < 2 {
      return None;
   }
   let hour = parts[0].parse::<u32>().ok()?;
   let minute = parts[1].parse::<u32>().ok()?;
   let second = parts
      .get(2)
      .and_then(|s| s.parse::<u32>().ok())
      .unwrap_or(0);
   Some((hour, minute, second))
}

fn normalize_updated_value(value: &mut Value) {
   match value {
      Value::Sequence(items) => {
         for item in items {
            if let Some(item) = item.as_mapping_mut() {
               if let Some(at) = item.get_mut(key("at")) {
                  normalize_date_value(at);
               }
            }
         }
      }
      Value::String(_) => {
         let mut map = Mapping::new();
         let mut date = value.clone();
         normalize_date_value(&mut date);
         map.insert(key("at"), date);
         *value = Value::Sequence(vec![Value::Mapping(map)]);
      }
      Value::Mapping(map) => {
         if let Some(at) = map.get_mut(key("at")) {
            normalize_date_value(at);
         }
         let old = value.clone();
         *value = Value::Sequence(vec![old]);
      }
      Value::Null => {
         *value = Value::Sequence(Vec::new());
      }
      _ => {}
   }
}

fn normalize_image(value: &mut Value) {
   let Some(map) = value.as_mapping() else {
      return;
   };
   if let Some(cdn) = map.get(key("cdn")).and_then(Value::as_str) {
      *value = Value::String(cdn.to_owned());
   }
}

fn normalize_series(value: &mut Value) {
   let Some(map) = value.as_mapping_mut() else {
      return;
   };
   if let Some(title) = map.remove(key("title"))
      && !map.contains_key(key("name"))
   {
      map.insert(key("name"), title);
   }
}

fn scalar_to_string(value: &Value) -> Option<String> {
   match value {
      Value::Number(n) => Some(n.to_string()),
      Value::Bool(b) => Some(b.to_string()),
      _ => None,
   }
}

fn normalize_date_value(value: &mut Value) {
   if let Some(s) = value.as_str()
      && let Some(normalized) = normalize_date(s)
   {
      *value = Value::String(normalized);
   }
}

fn normalize_date(raw: &str) -> Option<String> {
   let trimmed = raw.trim();
   let Some(t_idx) = trimmed.find('T') else {
      return None;
   };
   if t_idx != 10 {
      return None;
   }
   let date = &trimmed[..t_idx];
   if date.len() != 10 {
      return None;
   }

   let rest = &trimmed[t_idx + 1..];
   let offset_rel = rest.find(|c| c == '+' || c == '-');
   let (time, offset) = match offset_rel {
      Some(idx) => (&rest[..idx], Some(&rest[idx..])),
      None => (rest, None),
   };

   let parts: Vec<&str> = time.split(':').collect();
   let normalized_time = match parts.as_slice() {
      [h, m] if h.len() == 2 && m.len() == 2 => format!("{h}:{m}:00"),
      [hmm, s] if hmm.len() == 4 && s.len() == 2 => {
         format!("{}:{}:{s}", &hmm[..2], &hmm[2..])
      }
      [h, m, s] if h.len() == 2 && m.len() == 2 && s.len() == 2 => {
         format!("{h}:{m}:{s}")
      }
      _ => return None,
   };
   let out = match offset {
      Some(offset) => format!("{date}T{normalized_time}{offset}"),
      None => format!("{date} {normalized_time}"),
   };
   if out != trimmed { Some(out) } else { None }
}
