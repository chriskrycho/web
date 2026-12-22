use minijinja::{Environment, Value, value::Serde};
use nanohtml2text::html2text;

use crate::archive::Order;

pub(crate) fn add_all(env: &mut Environment) {
   env.add_filter("strip_tags", strip_tags);
   env.add_filter("sort_items", sort_items);
   env.add_filter("take", take);
}

fn strip_tags(value: String) -> String {
   html2text(value.as_str())
}

fn take(value: Value, count: usize) -> Result<Value, minijinja::Error> {
   Ok(value.try_iter()?.take(count).collect::<Vec<_>>().into())
}

// TODO: I should be able to assume collections are already sorted! There is
// no reason *ever* to manually sort them in-template; at most I would want to
// *reverse* the sort, but a pre-sorted collection type should make it cheap
// to do that with an iterator that can just use `Iterator::rev()`. This is a
// classic LLM pessimization, in other words.
//
// Additionally, items should be `Item` or a “view” thereof, *not* an arbitrary
// `Value` on which we need to perform this kind of operation. Supporting the
// above trivially is one of the very reasons we should go that way!
fn sort_items(
   items: Value,
   Serde(order): Serde<Order>,
) -> Result<Value, minijinja::Error> {
   let pairs = items
      .as_object()
      .and_then(|items| items.try_iter_pairs())
      .ok_or_else(|| {
         minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            "sort_items expects a collection item map",
         )
      })?;
   let mut items = pairs
      .map(|(_, item)| {
         let date = item.get_attr("date")?;
         let date = if date.is_none() { None } else { Some(date) };
         let path = item.get_attr("url")?.to_string();
         Ok((date, path, item))
      })
      .collect::<Result<Vec<_>, minijinja::Error>>()?;

   items.sort_by(|(left_date, left_path, _), (right_date, right_path, _)| {
      let dates = match (left_date, right_date) {
         (None, None) => std::cmp::Ordering::Equal,
         (None, Some(_)) => std::cmp::Ordering::Less,
         (Some(_), None) => std::cmp::Ordering::Greater,
         (Some(left), Some(right)) => {
            left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
         }
      };
      let dates = match order {
         Order::OldFirst => dates,
         Order::NewFirst => dates.reverse(),
      };
      dates.then_with(|| left_path.cmp(right_path))
   });

   Ok(items
      .into_iter()
      .map(|(_, _, item)| item)
      .collect::<Vec<_>>()
      .into())
}
