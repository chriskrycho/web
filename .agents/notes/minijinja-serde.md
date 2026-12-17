### The core lifetime constraint

The proposed borrowed view:

```rs
struct MetadataView<'a>(&'a item::Metadata);

impl Object for MetadataView<'_> { ... }
```

can compile by itself, but it cannot be passed through MiniJinja’s public API:

```rs
pub fn from_object<T: Object + Send + Sync + 'static>(value: T) -> Value
```

and rendering is:

```rs
pub fn render_str<V: Into<Value>>(&self, source: &str, ctx: V) -> Result<String, Error>
```

`Value` has no lifetime parameter and owns an `Arc<dyn Object>` with `'static` lifetime. It can be cloned, stored, or inspected after the call; MiniJinja therefore cannot allow it to contain `&'a T`. `impl Object for MetadataView<'_>` works, but `impl From<MetadataView<'_>> for Value` cannot call `from_object` unless the view owns its data or is `'static`.

So an `Object` view over borrowed data is not possible without unsafe lifetime erasure or an upstream lifetime-aware `Value`. A sound view has to hold `Arc`-backed data, not a reference.

### What an Arc-backed view can look like

```rs
#[derive(Debug)]
pub(crate) struct MetadataView(Arc<item::Metadata>);

impl Object for MetadataView {
   fn enumerate(self: &Arc<Self>) -> Enumerator {
      Enumerator::Str(&["title", "layout", "book", ...])
   }

   fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
      match key.as_str()? {
         "title" => Some(Value::from(self.0.title.as_deref())),
         "book" => Some(match &self.0.book {
            Some(book) => Value::from_dyn_object(Arc::new(BookView(Arc::clone(book)))),
            None => Value::from(()),
         }),
         _ => None,
      }
   }
}

impl From<MetadataView> for Value {
   fn from(view: MetadataView) -> Value {
      Value::from_object(view)
   }
}
```

`Value::from_dyn_object` accepts an `Arc<T>` where `T: Object + Send + Sync + 'static`; `Value` itself wraps that `Arc`.

There is an allocation detail in the sketch above: creating a *new* `Arc<BookView>` for every `data.book` lookup is an allocation, not just a refcount bump. There are two ways around that:

- Put `Object` implementations on the `Arc`-backed model type itself, so accessing a child is `Value::from_dyn_object(Arc::clone(&self.book))`: refcount bump, no allocation. This couples those model types to MiniJinja unless the impls live in a separate module.
- Keep separate view types, but make the view nodes themselves `Arc`-backed and cached/stored by their parent (for example, `Metadata` holds `Option<Arc<BookView>>`, or views are prebuilt once per page) so lookup reuses an existing `Arc`. Otherwise each accessed nested view does `Arc::new`.

`Object` requires `Send + Sync`, so `Arc` is the usable shared pointer; `Rc`/`Box` would not work as the backing near-reference.

### Ownership changes needed in `lx`

The current template contexts are entirely borrowed:

```rs
struct PageContext<'a, 's> {
   content: &'s str,
   data: &'s Metadata,
   path: &'s RootedPath,
   source: &'s Source,
   config: &'s Config,
   build_date: &'s str,
   archive: &'s Archive<'a>,
   collections: &'s BTreeMap<String, Collection<'a>>,
}
```

That borrowing extends through the model:

- `Metadata` is owned inline in `Page`/`Post`, and `Prepared::process` passes `&Metadata` to the template callback before an `Item` or `Page` exists. To use a `MetadataView` there, metadata would need to be `Arc<Metadata>` from `Metadata::resolved` onward (through `PreparedPage`, `ProcessedItem`, `Page`, and tests).
- `Source` is owned in a `Vec<Source>` and referenced by `Item<'s>`.
- `Collection<'a>` stores `&'a Item<'a>`.
- `Archive<'p>` stores `PostLink<'p>` containing `&'p Slug`.
- `PageContext` borrows `Config`, `Archive`, and `collections` from locals in `build.rs`.

An `Object` model therefore either needs:

1. **An owning/`Arc`-backed model layer**: `Arc<Metadata>`, `Arc<Source>`, `Arc<Item>`, owning `Archive`/collections (or `Arc` handles), and `RenderInfo` fields as `Arc`s; or
2. **Views that own an `Arc` to a shared owner plus a projection**, e.g. `BookView(Arc<Metadata>)` that knows the `book` field; and eager materialization for parts that remain borrowed (collections/archive).

The second avoids rewriting every data type, but each view type needs to know which parent/field it projects, and dynamic maps/lists still need owned enumerators (`Object::enumerate` returns an iterator with no borrow lifetime).

### What skipping `Serde` would affect

**Contexts and composite values**

- `templates::render` could take `Into<Value>`/`Value` directly instead of `impl Serialize`.
- `PageContext`, `PostContext`, and `RawContext` could become `Object` views or small `Value` maps whose entries are view objects.
- The manual `impl Serialize for Item<'_>` becomes an `ItemView`/`Object` with the same exposed fields.
- `Metadata`, `Config`, `Image`, `Rendered`, `Book`, `MusicalWork`, `Listen`, `Video`, `Archive`, `Collection`, etc. each need either a view or an eager `Value` conversion matching their current serialized shape (including null-versus-missing keys and `#[serde(tag = ...)]`/untagged behavior).

**Template functions**

The functions currently deserialize their arguments on every call:

| Function | Current deserialization | Possible non-Serde form |
|---|---|---|
| `url_for` | `RootedPath`, full `Config` | `&str`/`RootedPath` view + `&ConfigView` |
| `resolved_image` | `Option<Image>`, `Image` | `Option<&ImageView>` + `&ImageView` |
| `description`, `label_for` | subset structs | `&MetadataView`/`Arc<MetadataView>` |
| `sort_items` | `Order` | `&str` or typed enum object |
| `Date::call` | `DateFormat::deserialize` | match string/typed enum object |

MiniJinja has `ArgType` impls for `&T` and `Arc<T>` where `T: Object + 'static`, so if a context returns an `Object` value for a type, template functions can take `&ConfigView` or `Arc<MetadataView>` and downcast directly instead of deserializing.

**Globals and `Date`**

- `Order` and `DateFormat` are currently serialized as plain variant strings; they can be `Value::from("OldFirst")`-style values or small typed objects.
- `Date` already implements `Object` and `From<Date> for Value`; it needs no serialization wrapper.
- `description`/`label_for` currently use subset structs because serde cannot deserialize `ObjectRepr::Plain` dates out of `Metadata`; accepting `&MetadataView` removes that workaround.

The remaining scalar fields (`String`, `Option<String>`, `Vec<String>`, maps) still produce owned `Value`s when accessed. `Value::from(&str)` copies into an `Arc<str>` unless it fits MiniJinja’s small-string inline storage, so avoiding those copies as well would require fields like `Arc<str>` or custom sequence/map view objects.

### Options

- **Full view layer**: make the template-visible graph `Arc`-owned, add `Object`/view impls in `templates::view`, switch contexts and function args to them, and disable MiniJinja’s `serde` feature. This removes all serialization/deserialization in the template layer but requires either an `Arc`-owned model refactor or many parent-projection view types plus owned iterators for maps.
- **`Object` directly on Arc-backed model types**: fewer view wrapper types and no per-lookup view allocation, but template concerns live on the data types and requires `Arc` fields for nested composites.
- **Eager manual `Into<Value>` implementations**: eliminates MiniJinja’s `serde` feature and `Serde` wrappers while preserving borrowed contexts, but still eagerly builds the whole `Value` tree (and copies leaf data), and function arguments would either operate on `Value`s/strings or still need typed views.
- **Partial view rollout**: use views for `Metadata`/`Config`/`Image` and function arguments while keeping some Serde path for contexts or collections; less invasive, but doesn’t remove the `serde` feature until the rest is converted.

The main decisions before writing code are the ownership scope (`Arc`-backed model versus projection views), whether `Object` lives on model types or separate view types, and which dynamic containers (`Archive`, `Collection`, maps) become views versus eager values.
