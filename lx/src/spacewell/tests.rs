use std::fmt::Write;

use super::*;

fn apply(transform: fn(&str, &mut dyn Write) -> fmt::Result, content: &str) -> String {
   let mut output = String::new();
   transform(content, &mut output).expect("failed during transform");
   if output.is_empty() {
      content.to_owned()
   } else {
      output
   }
}

#[test]
fn wraps_em_dashes_with_hair_spaces_and_normalizes_entities() {
   for input in [
      "Wait—what?",
      "Wait&mdash;what?",
      "Wait&#8212;what?",
      "Wait&#x2014;what?",
   ] {
      assert_eq!(apply(em_dashes, input), "Wait\u{200A}—\u{200A}what?");
   }
}

#[test]
fn wraps_number_en_dashes_in_dash_wrap_with_thin_spaces() {
   let expected = "Pages <dash-wrap>10\u{2009}–\u{2009}20</dash-wrap>";
   for input in [
      "Pages 10–20",
      "Pages 10 – 20",
      "Pages 10&ndash;20",
      "Pages 10&ndash; 20",
      "Pages 10 &ndash; 20",
      "Pages 10&8211;20",
      "Pages 10&#x2013;20",
   ] {
      assert_eq!(apply(en_dashes, input), expected, "input: {input}");
   }
}

#[test]
fn wraps_bible_verse_and_fraction_en_dashes_as_numbers() {
   assert_eq!(
      apply(en_dashes, "John 3:16–18"),
      "John <dash-wrap>3:16\u{2009}–\u{2009}18</dash-wrap>"
   );
   assert_eq!(
      apply(en_dashes, "Use ⅓–½ of it"),
      "Use <dash-wrap>⅓\u{2009}–\u{2009}½</dash-wrap> of it"
   );
   assert_eq!(
      apply(en_dashes, "Use 1½–2 cups"),
      "Use <dash-wrap>1½\u{2009}–\u{2009}2</dash-wrap> cups"
   );
}

#[test]
fn wraps_word_en_dashes_in_dash_wrap_with_thin_spaces() {
   let expected = "<dash-wrap>East\u{2009}–\u{2009}West</dash-wrap>";
   for input in [
      "East–West",
      "East – West",
      "East&ndash;West",
      "East&ndash; West",
      "East &ndash; West",
      "East&8211;West",
      "East&x2013;West",
   ] {
      assert_eq!(apply(en_dashes, input), expected, "input: {input}");
   }
}

#[test]
fn wraps_unicode_words_and_attached_runs() {
   assert_eq!(
      apply(en_dashes, "café–bar"),
      "<dash-wrap>café\u{2009}–\u{2009}bar</dash-wrap>"
   );
   assert_eq!(
      apply(en_dashes, "foo10–20"),
      "<dash-wrap>foo10\u{2009}–\u{2009}20</dash-wrap>"
   );
   assert_eq!(
      apply(en_dashes, "foo.10–20"),
      "<dash-wrap>foo.10\u{2009}–\u{2009}20</dash-wrap>"
   );
}

#[test]
fn separates_chained_initials_with_hair_spaces() {
   assert_eq!(
      apply(initials, "J.R.R. Tolkien"),
      "J.\u{200A}R.\u{200A}R. Tolkien"
   );
   assert_eq!(
      apply(initials, "J.R.R.R. Tolkien"),
      "J.\u{200A}R.\u{200A}R.\u{200A}R. Tolkien"
   );
   assert_eq!(
      apply(initials, "See A.B. and C.D. now."),
      "See A.\u{200A}B. and C.\u{200A}D. now."
   );
}

#[test]
fn leaves_spaced_initials_and_non_chains_alone() {
   assert_eq!(apply(initials, "J. R. R. Tolkien"), "J. R. R. Tolkien");
   assert_eq!(apply(initials, "A.B"), "A.B");
   assert_eq!(apply(initials, "A.B.C"), "A.\u{200A}B.C");
   assert_eq!(apply(initials, "a.b.c."), "a.b.c.");
   assert_eq!(apply(initials, "Hello. World."), "Hello. World.");
}

#[test]
fn leaves_unchanged_transforms_untouched() {
   let mut pipeline = Pipeline::new("plain text");
   pipeline.apply(em_dashes).unwrap();
   pipeline.apply(en_dashes).unwrap();
   pipeline.apply(initials).unwrap();
   assert!(matches!(pipeline.into(), Cow::Borrowed("plain text")));
}

#[test]
fn pipeline_implements_fmt_write() {
   let mut pipeline = Pipeline::new("");
   let value = "world";
   pipeline
      .apply(|_, pipeline| write!(pipeline, "hello {value}"))
      .unwrap();
   let out: Cow<_> = pipeline.into();
   assert_eq!(out, "hello world");
}

#[test]
fn preserves_owned_stage_results() {
   assert_eq!(spacewell("plain text").unwrap(), "plain text");
   assert_eq!(
      spacewell("Wait—what?").unwrap(),
      "Wait\u{200A}—\u{200A}what?"
   );
   assert_eq!(
      spacewell("Pages 10–20").unwrap(),
      "Pages <dash-wrap>10\u{2009}–\u{2009}20</dash-wrap>"
   );
}

#[test]
fn applies_every_typography_rule_together() {
   assert_eq!(
      spacewell("J.R.R. Tolkien—wait, pp. 10–20.").unwrap(),
      "J.\u{200A}R.\u{200A}R. Tolkien\u{200A}—\u{200A}wait, pp. <dash-wrap>10\u{2009}–\u{2009}20.</dash-wrap>"
   );
}

#[test]
fn wraps_parentheses_in_open_and_close_tags() {
   assert_eq!(
      spacewell("See (this) now.").unwrap(),
      "See <open type=\"lparen\">(</open>this<close type=\"rparen\">)</close> now."
   );
}

#[test]
fn wraps_brackets_in_open_and_close_tags() {
   assert_eq!(
      spacewell("See [this] now.").unwrap(),
      "See <open type=\"lbracket\">[</open>this<close type=\"rbracket\">]</close> now."
   );
}
