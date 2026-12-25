#[cfg(test)]
mod tests;

pub(super) fn smarten(content: &str) -> String {
   let units = tokenize(content);
   let mut output = String::with_capacity(content.len());
   let mut prev: Option<char> = None;

   for (index, unit) in units.iter().enumerate() {
      let next = units.get(index + 1).map(|unit| unit.ch);
      let Some(quote) = unit.token else {
         output.push_str(unit.raw);
         prev = Some(unit.ch);
         continue;
      };

      let glyph = match quote {
         Token::StraightDouble => {
            if prev.is_some_and(|c| c.is_ascii_digit()) {
               output.push('″');
               prev = Some('″');
               continue;
            }
            let opening = opens_quote(prev, next);
            let glyph = if opening { '“' } else { '”' };
            let mut buffer = [0; 4];
            push(&mut output, opening, DOUBLE, glyph.encode_utf8(&mut buffer));
            glyph
         }
         Token::StraightSingle => {
            if prev.is_some_and(|c| c.is_ascii_digit()) {
               output.push('′');
               prev = Some('′');
               continue;
            }
            if is_between_words(prev, next) {
               output.push('’');
               prev = Some('’');
               continue;
            }
            let opening = opens_quote(prev, next);
            let glyph = if opening {
               if next.is_some_and(|c| c.is_ascii_digit())
                  || !has_closing_single_quote(&units, index)
               {
                  '’'
               } else {
                  '‘'
               }
            } else {
               '’'
            };
            let mut buffer = [0; 4];
            push(&mut output, opening, SINGLE, glyph.encode_utf8(&mut buffer));
            glyph
         }
         Token::CurlyDouble => {
            let opening = opens_quote(prev, next);
            push(&mut output, opening, DOUBLE, unit.raw);
            unit.ch
         }
         Token::CurlySingle => {
            if is_between_words(prev, next) {
               output.push_str(unit.raw);
               prev = Some(unit.ch);
               continue;
            }
            let opening = opens_quote(prev, next);
            push(&mut output, opening, SINGLE, unit.raw);
            unit.ch
         }
      };
      prev = Some(glyph);
   }

   output
}

const DOUBLE: &str = "double";
const SINGLE: &str = "single";

fn tokenize(input: &str) -> Vec<Quote<'_>> {
   let mut quotes = Vec::new();
   let mut rest = input;

   while !rest.is_empty() {
      if rest.starts_with('&')
         && let Some(quote) = Quote::parse(rest)
      {
         let len = quote.raw.len();
         quotes.push(quote);
         rest = &rest[len..];
         continue;
      }

      let ch = rest.chars().next().expect("rest is not empty");
      let len = ch.len_utf8();
      let token = match ch {
         '"' => Some(Token::StraightDouble),
         '\'' => Some(Token::StraightSingle),
         '“' | '”' | '„' => Some(Token::CurlyDouble),
         '‘' | '’' | '‚' => Some(Token::CurlySingle),
         _ => None,
      };
      quotes.push(Quote {
         raw: &rest[..len],
         ch,
         token,
      });
      rest = &rest[len..];
   }

   quotes
}

struct Quote<'a> {
   raw: &'a str,
   ch: char,
   token: Option<Token>,
}

impl Quote<'_> {
   fn parse(input: &str) -> Option<Quote<'_>> {
      let semicolon = input.find(';')?;
      if semicolon > 33 {
         return None;
      }
      let body = &input[1..semicolon];
      if body.is_empty() {
         return None;
      }

      let (ch, quote) = if let Some(number) = body.strip_prefix('#') {
         let codepoint = if let Some(hex) = number
            .strip_prefix('x')
            .or_else(|| number.strip_prefix('X'))
         {
            u32::from_str_radix(hex, 16).ok()?
         } else {
            number.parse::<u32>().ok()?
         };
         let ch = char::from_u32(codepoint)?;
         let quote = match ch {
            '"' => Some(Token::StraightDouble),
            '\'' => Some(Token::StraightSingle),
            '“' | '”' | '„' => Some(Token::CurlyDouble),
            '‘' | '’' | '‚' => Some(Token::CurlySingle),
            _ => None,
         };
         (ch, quote)
      } else if !body.bytes().all(|b| b.is_ascii_alphanumeric()) {
         return None;
      } else {
         match body {
            "quot" => ('"', Some(Token::StraightDouble)),
            "apos" => ('\'', Some(Token::StraightSingle)),
            "ldquo" => ('“', Some(Token::CurlyDouble)),
            "rdquo" => ('”', Some(Token::CurlyDouble)),
            "bdquo" => ('„', Some(Token::CurlyDouble)),
            "lsquo" => ('‘', Some(Token::CurlySingle)),
            "rsquo" => ('’', Some(Token::CurlySingle)),
            "sbquo" => ('‚', Some(Token::CurlySingle)),
            "nbsp" | "thinsp" | "hairsp" => (' ', None),
            "mdash" => ('—', None),
            "ndash" => ('–', None),
            _ => ('&', None),
         }
      };

      Some(Quote {
         raw: &input[..semicolon + 1],
         ch,
         token: quote,
      })
   }
}

#[derive(Clone, Copy)]
enum Token {
   StraightDouble,
   StraightSingle,
   CurlyDouble,
   CurlySingle,
}

fn push(output: &mut String, opening: bool, kind: &str, glyph: &str) {
   let tag = if opening { "open-quote" } else { "close-quote" };
   output.push('<');
   output.push_str(tag);
   output.push_str(" type=\"");
   output.push_str(kind);
   output.push_str("\">");
   output.push_str(glyph);
   output.push_str("</");
   output.push_str(tag);
   output.push('>');
}

fn opens_quote(prev: Option<char>, next: Option<char>) -> bool {
   match prev {
      None => true,
      Some(c) if c.is_whitespace() => true,
      Some('′' | '″') => {
         next.is_some_and(|n| !n.is_whitespace() && !is_closing_punctuation(n))
      }
      Some(
         '(' | '[' | '{' | '<' | '—' | '–' | '-' | '/' | ':' | '«' | '‹' | '¿' | '¡',
      ) => true,
      Some('“' | '‘' | '„' | '‚') => {
         next.is_some_and(|n| !n.is_whitespace() && !is_closing_punctuation(n))
      }
      Some(_) => false,
   }
}

fn is_closing_punctuation(c: char) -> bool {
   matches!(
      c,
      '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '>' | '»' | '›'
   )
}

fn is_between_words(prev: Option<char>, next: Option<char>) -> bool {
   prev.is_some_and(|c| c.is_alphanumeric()) && next.is_some_and(|c| c.is_alphanumeric())
}

fn has_closing_single_quote(units: &[Quote<'_>], index: usize) -> bool {
   units[index + 1..].iter().enumerate().any(|(offset, unit)| {
      let quote_index = index + 1 + offset;
      let is_single =
         matches!(unit.token, Some(Token::StraightSingle | Token::CurlySingle));
      let prev = quote_index
         .checked_sub(1)
         .and_then(|index| units.get(index))
         .map(|unit| unit.ch);
      let next = units.get(quote_index + 1).map(|unit| unit.ch);
      is_single && !is_between_words(prev, next)
   })
}
