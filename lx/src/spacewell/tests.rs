use super::*;

#[test]
fn wraps_em_dashes_with_hair_spaces_and_normalizes_entities() {
   for input in [
      "Wait—what?",
      "Wait&mdash;what?",
      "Wait&#8212;what?",
      "Wait&#x2014;what?",
   ] {
      assert_eq!(em_dashes(input), "Wait&hairsp;&mdash;&hairsp;what?");
   }
}

#[test]
fn wraps_number_en_dashes_in_dash_wrap_with_thin_spaces() {
   let expected = "Pages <dash-wrap>10&thinsp;&ndash;&thinsp;20</dash-wrap>";
   for input in [
      "Pages 10–20",
      "Pages 10 – 20",
      "Pages 10&ndash;20",
      "Pages 10&ndash; 20",
      "Pages 10 &ndash; 20",
      "Pages 10&8211;20",
      "Pages 10&#x2013;20",
   ] {
      assert_eq!(en_dashes(input), expected, "input: {input}");
   }
}

#[test]
fn wraps_bible_verse_and_fraction_en_dashes_as_numbers() {
   assert_eq!(
      en_dashes("John 3:16–18"),
      "John <dash-wrap>3:16&thinsp;&ndash;&thinsp;18</dash-wrap>"
   );
   assert_eq!(
      en_dashes("Use ⅓–½ of it"),
      "Use <dash-wrap>⅓&thinsp;&ndash;&thinsp;½</dash-wrap> of it"
   );
   assert_eq!(
      en_dashes("Use 1½–2 cups"),
      "Use <dash-wrap>1½&thinsp;&ndash;&thinsp;2</dash-wrap> cups"
   );
}

#[test]
fn wraps_word_en_dashes_in_dash_wrap_with_thin_spaces() {
   let expected = "<dash-wrap>East&thinsp;&ndash;&thinsp;West</dash-wrap>";
   for input in [
      "East–West",
      "East – West",
      "East&ndash;West",
      "East&ndash; West",
      "East &ndash; West",
      "East&8211;West",
      "East&x2013;West",
   ] {
      assert_eq!(en_dashes(input), expected, "input: {input}");
   }
}

#[test]
fn leaves_non_ascii_words_alone_like_the_javascript_version() {
   assert_eq!(en_dashes("café–bar"), "café–bar");
}

#[test]
fn separates_chained_initials_with_hair_spaces() {
   assert_eq!(initials("J.R.R. Tolkien"), "J.&hairsp;R.&hairsp;R. Tolkien");
   assert_eq!(
      initials("J.R.R.R. Tolkien"),
      "J.&hairsp;R.&hairsp;R.&hairsp;R. Tolkien"
   );
   assert_eq!(
      initials("See A.B. and C.D. now."),
      "See A.&hairsp;B. and C.&hairsp;D. now."
   );
}

#[test]
fn leaves_spaced_initials_and_non_chains_alone() {
   assert_eq!(initials("J. R. R. Tolkien"), "J. R. R. Tolkien");
   assert_eq!(initials("A.B"), "A.B");
   assert_eq!(initials("A.B.C"), "A.&hairsp;B.C");
   assert_eq!(initials("a.b.c."), "a.b.c.");
   assert_eq!(initials("Hello. World."), "Hello. World.");
}

#[test]
fn applies_every_typography_rule_together() {
   assert_eq!(
      spacewell("J.R.R. Tolkien—wait, pp. 10–20."),
      "J.&hairsp;R.&hairsp;R. Tolkien&hairsp;&mdash;&hairsp;wait, pp. <dash-wrap>10&thinsp;&ndash;&thinsp;20.</dash-wrap>"
   );
}
