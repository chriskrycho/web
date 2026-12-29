use std::borrow::Cow;

use super::*;

fn run(content: &str) -> Cow<'_, str> {
   let mut output = String::new();
   smarten(content, &mut output).expect("failed during transform");
   if output.is_empty() {
      Cow::Borrowed(content)
   } else {
      Cow::Owned(output)
   }
}

#[test]
fn leaves_text_without_quotes_borrowed() {
   assert!(matches!(run("plain text"), Cow::Borrowed(_)));
}

#[test]
fn curls_and_tags_double_quotes() {
   assert_eq!(
      run("He said \"hello\" to me."),
      "He said <open type=\"dquo\">“</open>hello<close type=\"dquo\">”</close> to me."
   );
   assert_eq!(
      run("\"Quoted\" he said."),
      "<open type=\"dquo\">“</open>Quoted<close type=\"dquo\">”</close> he said."
   );
}

#[test]
fn leaves_apostrophes_and_possessives_untagged() {
   assert_eq!(
      run("It's Chris's book, isn't it?"),
      "It’s Chris’s book, isn’t it?"
   );
}

#[test]
fn curls_and_tags_single_quotes() {
   assert_eq!(
      run("He said 'hello'."),
      "He said <open type=\"squo\">‘</open>hello<close type=\"squo\">’</close>."
   );
}

#[test]
fn handles_leading_single_quote_elisions() {
   assert_eq!(
      run("Back in '93 it was different."),
      "Back in <open type=\"squo\">’</open>93 it was different."
   );
   assert_eq!(
      run("The '90s and the 'rents."),
      "The <open type=\"squo\">’</open>90s and the <open type=\"squo\">’</open>rents."
   );
   assert_eq!(
      run("'Tis the season."),
      "<open type=\"squo\">’</open>Tis the season."
   );
}

#[test]
fn converts_quotes_after_digits_to_primes() {
   assert_eq!(
      run("He is 6'2\" tall; 3''' and 4''."),
      "He is 6′2″ tall; 3′<open type=\"squo\">‘</open><close type=\"squo\">’</close> and 4′<close type=\"squo\">’</close>."
   );
}

#[test]
fn tags_existing_curly_quotes_and_preserves_entities() {
   assert_eq!(
      run("“Curly” and „German“."),
      "<open type=\"dquo\">“</open>Curly<close type=\"dquo\">”</close> and <open type=\"dquo\">„</open>German<close type=\"dquo\">“</close>."
   );
   assert_eq!(
      run("&ldquo;Curly&rdquo; and &bdquo;German&ldquo;."),
      "<open type=\"dquo\">&ldquo;</open>Curly<close type=\"dquo\">&rdquo;</close> and <open type=\"dquo\">&bdquo;</open>German<close type=\"dquo\">&ldquo;</close>."
   );
   assert_eq!(
      run("It&#39;s a &quot;test&quot;."),
      "It’s a <open type=\"dquo\">“</open>test<close type=\"dquo\">”</close>."
   );
}
