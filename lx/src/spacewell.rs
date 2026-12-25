use std::sync::LazyLock;

use regex::Regex;

mod quotes;
#[cfg(test)]
mod tests;

pub fn spacewell(content: &str) -> String {
   let content = em_dashes(content);
   let content = en_dashes(&content);
   let content = initials(&content);
   quotes::smarten(&content)
}

// Top-level because used in both `em_dashes` and `initials`.
const HAIR_SP: &str = "&hairsp;";

fn em_dashes(content: &str) -> String {
   static EM_DASH_RE: LazyLock<Regex> = LazyLock::new(|| {
      Regex::new(r"(—|&mdash;|&#8212;|&#x2014;)").expect("valid em dash pattern")
   });

   const EM_DASH: &str = "&mdash;";

   EM_DASH_RE
      .replace_all(content, format!("{HAIR_SP}{EM_DASH}{HAIR_SP}"))
      .into_owned()
}

pub fn en_dashes(content: &str) -> String {
   static WORD_DASH_RE: LazyLock<Regex> = LazyLock::new(|| {
      Regex::new(r"([A-Za-z0-9_]+) ?(–|&ndash;|&8211;|&x2013;) ?([A-Za-z0-9_]+)")
         .expect("valid word en dash pattern")
   });

   static NUM_DASH_RE: LazyLock<Regex> = LazyLock::new(|| {
      Regex::new(
      r"([0-9:.⅒⅑⅛⅜⅝⅞⅐⅙⅚⅕⅖⅗⅘¼¾⅓⅔½]+) ?(–|&ndash;|&8211;|&#x2013;) ?([0-9:.⅒⅑⅛⅜⅝⅞⅐⅙⅚⅕⅖⅗⅘¼¾⅓⅔½]+)",
   )
   .expect("valid numeric en dash pattern")
   });

   const EN_DASH: &str = "&ndash;";
   const THIN_SP: &str = "&thinsp;";

   let en_dash_replacement = |caps: &regex::Captures<'_>| {
      format!(
         "<dash-wrap>{}{THIN_SP}{EN_DASH}{THIN_SP}{}</dash-wrap>",
         &caps[1], &caps[3]
      )
   };

   let numbered = NUM_DASH_RE.replace_all(content, en_dash_replacement);
   WORD_DASH_RE
      .replace_all(numbered.as_ref(), en_dash_replacement)
      .into_owned()
}

fn initials(content: &str) -> String {
   let bytes = content.as_bytes();
   let mut output = String::with_capacity(content.len());
   let mut index = 0;
   while index < bytes.len() {
      let follows_initials = index + 3 < bytes.len()
         && bytes[index].is_ascii_uppercase()
         && bytes[index + 1] == b'.'
         && bytes[index + 2].is_ascii_uppercase()
         && bytes[index + 3] == b'.';

      if follows_initials {
         output.push(bytes[index] as char);
         output.push('.');
         output.push_str(HAIR_SP);
         index += 2;
      } else {
         let ch = content[index..]
            .chars()
            .next()
            .expect("index must be on a character boundary");
         output.push(ch);
         index += ch.len_utf8();
      }
   }
   output
}
