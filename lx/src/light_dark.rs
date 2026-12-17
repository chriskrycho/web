use std::collections::BTreeMap;

use arborium_theme::{
   highlights::HIGHLIGHTS,
   theme::{Color as ThemeColor, Modifiers, Style as ThemeStyle, Theme as ArboriumTheme},
};

pub struct Config<'t, 's> {
   pub light: &'t arborium::theme::Theme,
   pub dark: &'t arborium::theme::Theme,
   pub selector_prefix: &'s str,
}

impl Config<'_, '_> {
   /// Transforms two Arborium themes into a single CSS output using `light-dark()`.
   ///
   /// # Returns
   ///
   /// A string containing CSS rules with `light-dark()` color values
   pub fn to_css(&self) -> String {
      let mut css = String::new();
      emit_theme_colors(self.light, self.dark, &mut css);
      emit_tag_styles(self.light, self.dark, self.selector_prefix, &mut css);
      css
   }
}

fn emit_tag_styles(
   light: &ArboriumTheme,
   dark: &ArboriumTheme,
   selector_prefix: &str,
   css: &mut String,
) {
   let light_styles = styles_by_tag(light);
   let dark_styles = styles_by_tag(dark);
   let tags = light_styles
      .keys()
      .chain(dark_styles.keys())
      .collect::<std::collections::BTreeSet<_>>();

   for tag in tags {
      let light_style = light_styles.get(tag.as_str());
      let dark_style = dark_styles.get(tag.as_str());
      let selector = if selector_prefix.is_empty() {
         format!("a-{tag}")
      } else {
         format!("{selector_prefix} a-{tag}")
      };
      let light_modifiers =
         light_style.map_or(Modifiers::default(), |style| style.modifiers);
      let dark_modifiers =
         dark_style.map_or(Modifiers::default(), |style| style.modifiers);
      let mut declarations = Vec::new();

      // <TODO/LLM: Mirrors arborium-theme/src/theme.rs::Theme::to_css for token foregrounds and modifiers.>
      if let Some(color) = color_pair(
         light_style.and_then(|style| style.fg),
         dark_style.and_then(|style| style.fg),
      ) {
         declarations.push(format!("color: {color};"));
      }

      emit_boolean_modifier(
         &mut declarations,
         css,
         BooleanModifier {
            selector: &selector,
            property: "font-weight",
            light_enabled: light_modifiers.bold,
            dark_enabled: dark_modifiers.bold,
            enabled_value: "bold",
            disabled_value: "normal",
         },
      );
      emit_boolean_modifier(
         &mut declarations,
         css,
         BooleanModifier {
            selector: &selector,
            property: "font-style",
            light_enabled: light_modifiers.italic,
            dark_enabled: dark_modifiers.italic,
            enabled_value: "italic",
            disabled_value: "normal",
         },
      );

      let light_decoration = text_decoration(light_modifiers);
      let dark_decoration = text_decoration(dark_modifiers);
      if light_decoration == dark_decoration {
         if let Some(decoration) = light_decoration {
            declarations.push(format!("text-decoration: {decoration};"));
         }
      } else {
         emit_mode_specific_property(
            css,
            ModeSpecificProperty {
               selector: &selector,
               property: "text-decoration",
               light_value: light_decoration.as_deref().unwrap_or("none"),
               dark_value: dark_decoration.as_deref().unwrap_or("none"),
            },
         );
      }

      if !declarations.is_empty() {
         emit_rule(css, &selector, &declarations);
      }
   }
}

fn styles_by_tag(theme: &ArboriumTheme) -> BTreeMap<String, ThemeStyle> {
   let mut parent_styles = std::collections::HashMap::new();
   // <TODO/LLM: Mirrors arborium-theme/src/theme.rs::Theme::to_css building its parent-style map.>
   for (index, definition) in HIGHLIGHTS.iter().enumerate() {
      if !definition.tag.is_empty() && !theme.styles[index].is_empty() {
         parent_styles.insert(definition.tag, &theme.styles[index]);
      }
   }

   let mut styles = BTreeMap::new();
   // <TODO/LLM: Mirrors arborium-theme/src/theme.rs::Theme::to_css preferring own style, then parent_tag, once per tag.>
   for (index, definition) in HIGHLIGHTS.iter().enumerate() {
      if definition.tag.is_empty() || styles.contains_key(definition.tag) {
         continue;
      }
      let style = if !theme.styles[index].is_empty() {
         Some(&theme.styles[index])
      } else {
         parent_styles.get(definition.parent_tag).copied()
      };
      if let Some(style) = style.filter(|style| !style.is_empty()) {
         styles.insert(definition.tag.to_owned(), style.clone());
      }
   }
   styles
}

fn emit_theme_colors(light: &ArboriumTheme, dark: &ArboriumTheme, css: &mut String) {
   let mut declarations = Vec::new();
   // <TODO/LLM: Mirrors arborium-theme/src/theme.rs::Theme::to_css emitting foreground as color and --fg.>
   if let Some(color) = color_pair(light.foreground, dark.foreground) {
      declarations.push(format!("color: {color};"));
      declarations.push(format!("--fg: {color};"));
   }
   if let Some(color) = color_pair(accent_color(light), accent_color(dark)) {
      declarations.push(format!("--accent: {color};"));
   }
   if let Some(color) = color_pair(muted_color(light), muted_color(dark)) {
      declarations.push(format!("--muted: {color};"));
   }
   if !declarations.is_empty() {
      emit_rule(css, "pre:has(code)", &declarations);
   }
}

fn accent_color(theme: &ArboriumTheme) -> Option<ThemeColor> {
   // <TODO/LLM: Mirrors arborium-theme/src/theme.rs::Theme::to_css falling back function, keyword, then foreground for --accent.>
   style_color(theme, "function")
      .or_else(|| style_color(theme, "keyword"))
      .or(theme.foreground)
}

fn muted_color(theme: &ArboriumTheme) -> Option<ThemeColor> {
   // <TODO/LLM: Mirrors arborium-theme/src/theme.rs::Theme::to_css falling back comment to 30% lightened or darkened foreground.>
   style_color(theme, "comment").or_else(|| {
      theme.foreground.map(|foreground| {
         if theme.is_dark {
            foreground.darken(0.3)
         } else {
            foreground.lighten(0.3)
         }
      })
   })
}

fn style_color(theme: &ArboriumTheme, name: &str) -> Option<ThemeColor> {
   // <TODO/LLM: Resolves category names through arborium-theme/src/highlights.rs::HIGHLIGHTS.>
   let index = HIGHLIGHTS
      .iter()
      .position(|definition| definition.name == name)?;
   theme.styles[index].fg
}

fn color_pair(light: Option<ThemeColor>, dark: Option<ThemeColor>) -> Option<String> {
   match (light, dark) {
      (None, None) => None,
      (Some(light), Some(dark)) if light == dark => Some(light.to_hex()),
      (Some(light), Some(dark)) => {
         Some(format!("light-dark({}, {})", light.to_hex(), dark.to_hex()))
      }
      (Some(light), None) => {
         Some(format!("light-dark({}, currentColor)", light.to_hex()))
      }
      (None, Some(dark)) => Some(format!("light-dark(currentColor, {})", dark.to_hex())),
   }
}

fn text_decoration(modifiers: Modifiers) -> Option<String> {
   // <TODO/LLM: Mirrors arborium-theme/src/theme.rs::Theme::to_css combining underline and strikethrough.>
   let mut decorations = Vec::new();
   if modifiers.underline {
      decorations.push("underline");
   }
   if modifiers.strikethrough {
      decorations.push("line-through");
   }
   (!decorations.is_empty()).then(|| decorations.join(" "))
}

struct BooleanModifier<'a> {
   selector: &'a str,
   property: &'a str,
   light_enabled: bool,
   dark_enabled: bool,
   enabled_value: &'a str,
   disabled_value: &'a str,
}

fn emit_boolean_modifier(
   declarations: &mut Vec<String>,
   css: &mut String,
   modifier: BooleanModifier<'_>,
) {
   // <TODO/LLM: Mirrors arborium-theme/src/theme.rs::Theme::to_css mapping bold and italic to font properties.>
   if modifier.light_enabled == modifier.dark_enabled {
      if modifier.light_enabled {
         declarations.push(format!(
            "{}: {};",
            modifier.property, modifier.enabled_value
         ));
      }
   } else {
      emit_mode_specific_property(
         css,
         ModeSpecificProperty {
            selector: modifier.selector,
            property: modifier.property,
            light_value: if modifier.light_enabled {
               modifier.enabled_value
            } else {
               modifier.disabled_value
            },
            dark_value: if modifier.dark_enabled {
               modifier.enabled_value
            } else {
               modifier.disabled_value
            },
         },
      );
   }
}

struct ModeSpecificProperty<'a> {
   selector: &'a str,
   property: &'a str,
   light_value: &'a str,
   dark_value: &'a str,
}

fn emit_mode_specific_property(css: &mut String, property: ModeSpecificProperty<'_>) {
   for (scheme, value) in [
      ("light", property.light_value),
      ("dark", property.dark_value),
   ] {
      css.push_str(&format!("@media (prefers-color-scheme: {scheme}) {{\n"));
      emit_rule(
         css,
         property.selector,
         &[format!("{}: {value};", property.property)],
      );
      css.push_str("}\n");
   }
   for (class, value) in [
      ("light", property.light_value),
      ("dark", property.dark_value),
   ] {
      emit_rule(
         css,
         &format!(".{class} {}", property.selector),
         &[format!("{}: {value};", property.property)],
      );
   }
}

fn emit_rule(css: &mut String, selector: &str, declarations: &[String]) {
   css.push_str(selector);
   css.push_str(" { ");
   css.push_str(&declarations.join(" "));
   css.push_str(" }\n");
}

#[cfg(test)]
mod tests {
   use super::*;

   fn highlight_index(name: &str) -> usize {
      HIGHLIGHTS
         .iter()
         .position(|definition| definition.name == name)
         .unwrap()
   }

   #[test]
   fn test_to_light_dark_css_with_builtin_themes() {
      let result = Config {
         light: &arborium::theme::builtin::alabaster(),
         dark: &arborium::theme::builtin::ayu_dark(),
         selector_prefix: "",
      }
      .to_css();

      // Verify the output contains expected structure
      assert!(
         result.contains("light-dark("),
         "Output should contain light-dark() function"
      );

      // Verify it contains some common arborium tags
      assert!(result.contains("a-k"), "Should contain a-k tag");
      assert!(result.contains("a-f"), "Should contain a-f tag");
      assert!(result.contains("a-s"), "Should contain a-s tag");

      // Verify the format is correct (tag { color: ... })
      assert!(
         result.contains("{ color: "),
         "Should have color property declarations"
      );
   }

   #[test]
   fn emits_modifier_only_highlights() {
      let light = arborium::theme::builtin::alabaster();
      let dark = arborium::theme::builtin::catppuccin_mocha();

      let result = Config {
         light: &light,
         dark: &dark,
         selector_prefix: "",
      }
      .to_css();

      assert!(result.contains("a-em { font-style: italic; }"));
      assert!(result.contains("a-st { font-weight: bold; }"));
      assert!(result.contains("a-tx { text-decoration: line-through; }"));
   }

   #[test]
   fn uses_current_color_when_a_tag_is_missing_from_one_theme() {
      let mut light = ArboriumTheme::new("Light");
      let dark = ArboriumTheme::new("Dark");
      light.set_style(
         highlight_index("function"),
         ThemeStyle::new().fg(ThemeColor::new(18, 52, 86)),
      );

      let result = Config {
         light: &light,
         dark: &dark,
         selector_prefix: "",
      }
      .to_css();

      assert!(result.contains("a-f { color: light-dark(#123456, currentColor); }"));
   }

   #[test]
   fn emits_differing_modifiers_for_each_color_mode() {
      let mut light = ArboriumTheme::new("Light");
      let dark = ArboriumTheme::new("Dark");
      light.set_style(highlight_index("text.emphasis"), ThemeStyle::new().italic());

      let result = Config {
         light: &light,
         dark: &dark,
         selector_prefix: "",
      }
      .to_css();

      assert!(result.contains("@media (prefers-color-scheme: light)"));
      assert!(result.contains("a-em { font-style: italic; }"));
      assert!(result.contains("@media (prefers-color-scheme: dark)"));
      assert!(result.contains("a-em { font-style: normal; }"));
      assert!(result.contains(".light a-em { font-style: italic; }"));
      assert!(result.contains(".dark a-em { font-style: normal; }"));
   }

   #[test]
   fn emits_foreground_accents_and_muted_colors_without_theme_backgrounds() {
      let mut light = ArboriumTheme::new("Light");
      let mut dark = ArboriumTheme::new("Dark");
      light.is_dark = false;
      light.background = Some(ThemeColor::new(1, 2, 3));
      dark.background = Some(ThemeColor::new(4, 5, 6));
      light.foreground = Some(ThemeColor::new(20, 30, 40));
      dark.foreground = Some(ThemeColor::new(50, 60, 70));
      light.set_style(
         highlight_index("function"),
         ThemeStyle::new().fg(ThemeColor::new(80, 90, 100)),
      );
      dark.set_style(
         highlight_index("function"),
         ThemeStyle::new().fg(ThemeColor::new(110, 120, 130)),
      );
      light.set_style(
         highlight_index("comment"),
         ThemeStyle::new().fg(ThemeColor::new(140, 150, 160)),
      );
      dark.set_style(
         highlight_index("comment"),
         ThemeStyle::new().fg(ThemeColor::new(170, 180, 190)),
      );

      let result = Config {
         light: &light,
         dark: &dark,
         selector_prefix: "",
      }
      .to_css();

      assert!(result.contains("pre:has(code) { color: light-dark(#141e28, #323c46);"));
      assert!(result.contains("--accent: light-dark(#505a64, #6e7882);"));
      assert!(result.contains("--muted: light-dark(#8c96a0, #aab4be);"));
      assert!(!result.contains("background"));
      assert!(!result.contains("--bg"));
      assert!(!result.contains("--surface"));
   }
}
