---cargo
[package]
edition = "2024"
---

//! Compute per-file typography-expansion ratio statistics for a Markdown corpus.
//!
//! Run with:
//!
//! ```console
//! cargo +nightly scripts/smarten-expansion-ratio.rs ~/dev/chriskrycho/v5.chriskrycho.com/site
//! ```
//!
//! For a release build:
//!
//! ```console
//! cargo +nightly run --release --manifest-path scripts/smarten-expansion-ratio.rs -- ~/dev/chriskrycho/v5.chriskrycho.com/site
//! ```

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
   let Some(root) = std::env::args().nth(1) else {
      eprintln!("usage: cargo +nightly scripts/smarten-expansion-ratio.rs <path>");
      std::process::exit(2);
   };
   let root = PathBuf::from(root);

   let mut files = Vec::new();
   collect_markdown_files(&root, &mut files)?;
   files.sort();
   println!("files checked={}\n", files.len());

   let mut ratios: [Vec<f64>; 5] =
      std::array::from_fn(|_| Vec::with_capacity(files.len()));

   for file in &files {
      let content = fs::read_to_string(file)?;
      let bytes = content.len();
      let counts = [
         count_quotes(&content),
         count_em_dashes(&content),
         count_en_dashes(&content),
         count_initials(&content),
      ];
      let total: usize = counts.iter().sum();
      for (ratios, count) in ratios.iter_mut().zip(counts.into_iter().chain([total])) {
         let ratio = if bytes == 0 {
            0.0
         } else {
            count as f64 / bytes as f64
         };
         ratios.push(ratio);
      }
   }

   let labels = ["quotes", "em_dashes", "en_dashes", "initials", "total"];
   for (label, ratios) in labels.into_iter().zip(ratios.iter_mut()) {
      ratios.sort_by(f64::total_cmp);

      let count = ratios.len();
      let mean = ratios.iter().sum::<f64>() / count as f64;
      let median = if count % 2 == 1 {
         ratios[count / 2]
      } else {
         (ratios[count / 2 - 1] + ratios[count / 2]) / 2.0
      };
      let max = ratios.last().copied().unwrap_or(0.0);

      println!("{label}:");
      println!("mean={mean:.9}");
      println!("median={median:.9}");
      println!("max={max:.9}");
      println!();
   }

   Ok(())
}

fn collect_markdown_files(dir: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
   for entry in fs::read_dir(dir)? {
      let entry = entry?;
      let path = entry.path();
      if entry.file_type()?.is_dir() {
         collect_markdown_files(&path, files)?;
      } else if path.extension().is_some_and(|ext| ext == "md") {
         files.push(path);
      }
   }
   Ok(())
}

fn count_quotes(content: &str) -> usize {
   content
      .chars()
      .filter(|c| matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’' | '„' | '‚'))
      .count()
      + count_entities(
         content,
         &[
            "&quot;", "&apos;", "&ldquo;", "&rdquo;", "&bdquo;", "&lsquo;", "&rsquo;",
            "&sbquo;",
         ],
      )
}

fn count_em_dashes(content: &str) -> usize {
   content.matches('—').count()
      + count_entities(content, &["&mdash;", "&#8212;", "&#x2014;"])
}

fn count_en_dashes(content: &str) -> usize {
   content.matches('–').count()
      + count_entities(content, &["&ndash;", "&8211;", "&#x2013;", "&x2013;"])
}

fn count_entities(content: &str, entities: &[&str]) -> usize {
   entities
      .iter()
      .map(|entity| content.matches(entity).count())
      .sum()
}

fn count_initials(content: &str) -> usize {
   let bytes = content.as_bytes();
   let mut count = 0;
   let mut index = 0;
   while index < bytes.len() {
      if is_initials(bytes, index) {
         count += 1;
         index += 2;
      } else {
         index += 1;
      }
   }
   count
}

fn is_initials(bytes: &[u8], index: usize) -> bool {
   index + 3 < bytes.len()
      && bytes[index].is_ascii_uppercase()
      && bytes[index + 1] == b'.'
      && bytes[index + 2].is_ascii_uppercase()
      && bytes[index + 3] == b'.'
}
