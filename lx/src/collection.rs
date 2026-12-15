use std::collections::{BTreeMap, HashMap};

use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::page::{Item, ItemContent};

// TODO: collection creation should really be a matter of *filtering* over a
// given set of items, and all of the path handling shenanigans here should be
// extracted to be metadata attached to items when collecting them from the file
// system, *not* things that `Collection` knows about.
//
// I am leaving this as-is for the moment for the sake of steady incremental
// progress, but it *must* be rewritten as part of building up the taxonomies in
// the general case (next).
//
// Additionally, the implementation here implicitly treats the top-level
// `BTreeMap` as the definition of a “collection”, which is *sort of* correct,
// but ultimately that should be a real type, I think.
pub fn from_items<'a>(
   items: &'a [Item<'a>],
   content_dir: &Utf8Path,
) -> BTreeMap<String, Collection<'a>> {
   let mut collections = BTreeMap::<String, Collection<'a>>::new();

   for item in items {
      // TODO: When reworking this, make sure that the path handling is done in a way that
      // is a bit more robust and less _ad hoc_. A lot of this information is already
      // checked elsewhere; find a way to include that!
      let Ok(relative_source) = item.source().path.strip_prefix(content_dir) else {
         continue;
      };

      let Some(parent) = relative_source.parent() else {
         continue;
      };

      // TODO: an open question here whether `Raw` items should be included in collections
      // or not. My intuition (which an LLM matched in its generated output) was that the
      // answer is “no”, because there is none of the associated metadata.
      let item_id = match &item.content {
         ItemContent::Page(page) => &page.id,
         ItemContent::Post(post) => &post.page.id,
         ItemContent::Raw(_) => continue,
      };

      let mut collection_path = Utf8PathBuf::new();
      for component in parent.components() {
         collection_path.push(component);
         let path = collection_path.as_str().to_owned();
         let collection = collections
            .entry(path.clone())
            .or_insert_with(|| Collection {
               id: Id::for_path(&path),
               name: path,
               items: HashMap::new(),
            });
         collection.items.insert(item_id.clone(), item);
      }
   }

   collections
}

#[derive(Debug, Hash, PartialEq, Eq, PartialOrd, Deserialize, Serialize)]
#[repr(transparent)]
pub struct Id(uuid::Uuid);

impl Id {
   fn for_path(path: &str) -> Self {
      Self(Uuid::new_v5(&Uuid::NAMESPACE_OID, path.as_bytes()))
   }
}

#[derive(Serialize)]
pub struct Collection<'a> {
   pub id: Id,
   pub name: String,
   pub items: HashMap<crate::page::Id, &'a Item<'a>>,
}
