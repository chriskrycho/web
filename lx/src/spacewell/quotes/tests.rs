use super::*;

#[test]
fn curls_and_tags_double_quotes() {
   assert_eq!(
      smarten("He said \"hello\" to me."),
      "He said <open-quote type=\"double\">“</open-quote>hello<close-quote type=\"double\">”</close-quote> to me."
   );
   assert_eq!(
      smarten("\"Quoted\" he said."),
      "<open-quote type=\"double\">“</open-quote>Quoted<close-quote type=\"double\">”</close-quote> he said."
   );
}

#[test]
fn leaves_apostrophes_and_possessives_untagged() {
   assert_eq!(
      smarten("It's Chris's book, isn't it?"),
      "It’s Chris’s book, isn’t it?"
   );
}

#[test]
fn curls_and_tags_single_quotes() {
   assert_eq!(
      smarten("He said 'hello'."),
      "He said <open-quote type=\"single\">‘</open-quote>hello<close-quote type=\"single\">’</close-quote>."
   );
}

#[test]
fn handles_leading_single_quote_elisions() {
   assert_eq!(
      smarten("Back in '93 it was different."),
      "Back in <open-quote type=\"single\">’</open-quote>93 it was different."
   );
   assert_eq!(
      smarten("The '90s and the 'rents."),
      "The <open-quote type=\"single\">’</open-quote>90s and the <open-quote type=\"single\">’</open-quote>rents."
   );
   assert_eq!(
      smarten("'Tis the season."),
      "<open-quote type=\"single\">’</open-quote>Tis the season."
   );
}

#[test]
fn converts_quotes_after_digits_to_primes() {
   assert_eq!(
      smarten("He is 6'2\" tall; 3''' and 4''."),
      "He is 6′2″ tall; 3′<open-quote type=\"single\">‘</open-quote><close-quote type=\"single\">’</close-quote> and 4′<close-quote type=\"single\">’</close-quote>."
   );
}

#[test]
fn tags_existing_curly_quotes_and_preserves_entities() {
   assert_eq!(
      smarten("“Curly” and „German“."),
      "<open-quote type=\"double\">“</open-quote>Curly<close-quote type=\"double\">”</close-quote> and <open-quote type=\"double\">„</open-quote>German<close-quote type=\"double\">“</close-quote>."
   );
   assert_eq!(
      smarten("&ldquo;Curly&rdquo; and &bdquo;German&ldquo;."),
      "<open-quote type=\"double\">&ldquo;</open-quote>Curly<close-quote type=\"double\">&rdquo;</close-quote> and <open-quote type=\"double\">&bdquo;</open-quote>German<close-quote type=\"double\">&ldquo;</close-quote>."
   );
   assert_eq!(
      smarten("It&#39;s a &quot;test&quot;."),
      "It’s a <open-quote type=\"double\">“</open-quote>test<close-quote type=\"double\">”</close-quote>."
   );
}
