//! Plugin SVG icons for Desktop Phoenix.
//!
//! GPUI's `svg().path(path)` loads its bytes through Discord's asset loader
//! and fills the shape with the element's text color. Plugins hand the runtime
//! SVG source, which [`register`] files under a `sunbird/icons/` path, and the
//! hooked loader answers those paths with the source, in a `Vec` from Discord's
//! own allocator, which Discord frees when it is done.

use std::{
   collections::HashMap,
   sync::{
      LazyLock,
      OnceLock,
      PoisonError,
      RwLock,
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::IconSpec;
use phoenix_sigs::locate::svg::asset_load;

use crate::{
   gpui,
   icon_packs,
};

/// What the loader returns: `Vec<u8>` as `{cap, ptr, len}`, or `NOT_FOUND` in
/// the first word.
#[repr(C)]
struct Loaded {
   cap: usize,
   ptr: *mut u8,
   len: usize,
}

type AssetLoadFn = unsafe extern "C" fn(*mut Loaded, *const u8, usize) -> *mut Loaded;

/// `Svg::path`'s signature: `(sret, svg, path ptr, path len) -> Svg`.
type SvgPathFn = unsafe extern "C" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8;

static ORIG_SVG_PATH: OnceLock<SvgPathFn> = OnceLock::new();

const PREFIX: &str = "sunbird/icons/";
/// Longest accepted icon value.
pub const MAX_SVG: usize = 64 * 1024;
const MAX_ICONS: usize = 1024;

static ORIG_LOAD: OnceLock<AssetLoadFn> = OnceLock::new();
/// SVG source by asset path.
type Icons = HashMap<&'static str, Box<[u8]>>;

static ICONS: LazyLock<RwLock<Icons>> = LazyLock::new(|| RwLock::new(HashMap::new()));

/// Whether plugin icons can be loaded and drawn.
pub fn ready() -> bool {
   ORIG_LOAD.get().is_some() && gpui::svg_ready()
}

/// Files `svg` under a path named for its contents and returns the path, or
/// nothing when icons cannot be drawn or the source is unusable.
pub fn register(svg: &str) -> Option<&'static str> {
   if !ready() || svg.is_empty() || svg.len() > MAX_SVG || !svg.contains("<svg") {
      return None;
   }
   let path = format!("{PREFIX}{:016x}.svg", fnv1a(svg.as_bytes()));
   let mut icons = ICONS.write().unwrap_or_else(PoisonError::into_inner);
   if let Some((&known, _)) = icons.get_key_value(path.as_str()) {
      return Some(known);
   }
   if icons.len() >= MAX_ICONS {
      return None;
   }
   let path = gpui::intern_str(&path);
   icons.insert(path, svg.as_bytes().into());
   drop(icons);
   Some(path)
}

/// The first `fill="#rrggbb"` in `svg` as opaque ARGB. GPUI draws an SVG as
/// one shape tinted a single color, so a page icon takes its own fill the way
/// phones, which show the SVG as an image, already draw it.
pub fn fill(svg: &str) -> Option<u32> {
   first_color(svg, "fill").map(|(_, color)| color)
}

/// `svg`'s first `fill="#rrggbb"` shapes and its first `stroke="#rrggbb"`
/// lines apart, each with its color, for a tint to draw one over the other.
pub fn layers(svg: &str) -> Option<[(IconSpec, u32); 2]> {
   let (fill, stroke) = (first_color(svg, "fill")?, first_color(svg, "stroke")?);
   // The tint carries each color's opacity, so the shapes it masks keep none.
   let opaque = ["fill", "stroke"]
      .into_iter()
      .fold(svg.to_owned(), |svg, name| {
         let element = colored(&svg, name).and_then(|element| {
            let (head, rest) = element.split_once(&format!(" {name}-opacity=\""))?;
            Some((element, format!("{head}{}", rest.split_once('"')?.1)))
         });
         match element {
            Some((element, opaque)) => svg.replacen(element, &opaque, 1),
            None => svg,
         }
      });
   let without = |name: &str, hex: &str| {
      let set = format!("{name}=\"#{hex}\"");
      IconSpec::Svg(opaque.replace(&set, &format!("{name}=\"none\"")))
   };
   Some([
      (without("fill", fill.0), stroke.1),
      (without("stroke", stroke.0), fill.1),
   ])
}

/// The opening tag of the element `svg`'s first `name="#"` is in.
fn colored<'s>(svg: &'s str, name: &str) -> Option<&'s str> {
   let at = svg.find(&format!("{name}=\"#"))?;
   let element = &svg[svg[..at].rfind('<')?..];
   Some(element.split_once('>').map_or(element, |(tag, _)| tag))
}

/// `svg`'s first `name="#rrggbb"`, as its digits and as ARGB with that
/// element's `name-opacity`.
#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "the opacity is clamped to 0..=1 first, so the alpha is 0..=255"
)]
fn first_color<'s>(svg: &'s str, name: &str) -> Option<(&'s str, u32)> {
   let (_, rest) = svg.split_once(&format!("{name}=\"#"))?;
   let hex = rest
      .get(..6)
      .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))?;
   if rest.as_bytes().get(6) != Some(&b'"') {
      return None;
   }
   u32::from_str_radix(hex, 16).ok().map(|rgb| {
      let alpha = colored(svg, name)
         .unwrap_or_default()
         .split_once(&format!("{name}-opacity=\""))
         .and_then(|(_, rest)| rest.split_once('"'))
         .and_then(|(opacity, _)| opacity.parse::<f32>().ok())
         .map_or(0xFF, |opacity| {
            (opacity.clamp(0.0, 1.0) * 255.0).round() as u32
         });
      (hex, alpha << 24 | rgb)
   })
}

/// The asset path GPUI's `svg()` draws `icon` from: a plugin's SVG source
/// filed by [`register`], or one of Discord's own `icons/<Name>.svg` Mana
/// icons. URL icons have none.
pub fn path(icon: &IconSpec) -> Option<&'static str> {
   match icon {
      IconSpec::Svg(svg) => register(svg),
      IconSpec::Mana(name) => {
         let name = crate::context_menu::mana_name(name)?;
         ready().then(|| gpui::intern_str(&format!("icons/{name}.svg")))
      },
      IconSpec::Url(_) => None,
   }
}

fn fnv1a(bytes: &[u8]) -> u64 {
   bytes.iter().fold(0xCBF2_9CE4_8422_2325, |hash, &byte| {
      (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3)
   })
}

/// Resolves the `Img` builders, then hooks Discord's asset loader during
/// [`crate::prepare`] once [`gpui::locate_svg`] found the `Svg` builders.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   // Images don't need `Svg`, so they still draw when its locator misses.
   gpui::locate_img(ix);
   if !gpui::svg_ready() {
      return;
   }
   let found = crate::located::get("svg::asset_load", || asset_load(ix));
   let load = match found {
      Ok(load) => load,
      Err(err) => {
         log::warn!("desktop icons: {err}, icons fall back to text");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord threads execute; `load_detour`
   // has the loader's `(sret, path ptr, path len)` signature (adapted via
   // `sret_callee`/`sret_caller` on arm64).
   if let Some(orig) = unsafe {
      crate::hook_sret::<AssetLoadFn>(
         image,
         load,
         load_detour as *const () as usize,
         "desktop icons: asset loader hook failed",
      )
   } {
      let _ = ORIG_LOAD.set(orig);
      log::info!("desktop icons: hooked the asset loader @ {load:#x}");
   }
   // `Svg::path` is where Mana icons are resolved, before the asset loader,
   // and the pack paths it hands out are served by the loader hook above.
   if ORIG_LOAD.get().is_some()
      && let Some(target) = crate::gpui::svg_path_target()
      && let Some(orig) = unsafe {
         crate::hook_sret::<SvgPathFn>(
            image,
            target,
            svg_path_detour as *const () as usize,
            "desktop icons: Svg::path hook failed",
         )
      }
   {
      let _ = ORIG_SVG_PATH.set(orig);
      log::info!("desktop icons: hooked Svg::path @ {target:#x}");
   }
}

/// Draws a pack icon in place of a Mana icon: `Svg::path` gets the pack's asset
/// path, which [`load_detour`] serves.
unsafe extern "C" fn svg_path_detour(
   sret: *mut u8,
   svg: *mut u8,
   path: *const u8,
   len: usize,
) -> *mut u8 {
   if !path.is_null() && (1..200).contains(&len) {
      // SAFETY: `Svg::path` gets `len` bytes of UTF-8.
      let text = unsafe { std::slice::from_raw_parts(path, len) };
      if let Ok(text) = std::str::from_utf8(text)
         && let Some(name) = mana_icon(text)
         && let Some(packed) = icon_packs::path(&name)
      {
         let Some(orig) = ORIG_SVG_PATH.get().copied() else {
            return sret;
         };
         // SAFETY: forwards the builder's arguments with the pack's path.
         return unsafe { orig(sret, svg, packed.as_ptr(), packed.len()) };
      }
   }
   let Some(orig) = ORIG_SVG_PATH.get().copied() else {
      return sret;
   };
   // SAFETY: forwards the builder's arguments.
   unsafe { orig(sret, svg, path, len) }
}

unsafe extern "C" fn load_detour(sret: *mut Loaded, path: *const u8, len: usize) -> *mut Loaded {
   if !path.is_null() && len > PREFIX.len() && len < 256 && !sret.is_null() {
      // SAFETY: the loader's path, `len` bytes of UTF-8.
      let bytes = unsafe { std::slice::from_raw_parts(path, len) };
      let text = std::str::from_utf8(bytes).ok();
      if let Some(owned) = text
         .and_then(crate::elements::wallpaper::asset)
         .and_then(|bytes| copy_bytes(&bytes[..]))
      {
         // SAFETY: `sret` is the loader's result slot.
         unsafe { sret.write(owned) };
         return sret;
      }
      // A pack icon, filed under [`icon_packs::PACK`] by `Svg::path`, after
      // the generation that keeps a switched pack's paths apart.
      if let Some(owned) = text
         .and_then(|path| path.strip_prefix(icon_packs::PACK))
         .and_then(|rest| rest.split_once('/').map(|(_, name)| name))
         .and_then(icon_packs::icon)
         .and_then(|svg| copy_bytes(&svg))
      {
         // SAFETY: `sret` is the loader's result slot.
         unsafe { sret.write(owned) };
         return sret;
      }
      if let Some(path) = text.filter(|path| path.starts_with(PREFIX))
         && let Some(owned) = copy_icon(path)
      {
         // SAFETY: `sret` is the loader's result slot.
         unsafe { sret.write(owned) };
         return sret;
      }
   }
   let Some(orig) = ORIG_LOAD.get().copied() else {
      return sret;
   };
   // SAFETY: forwards the loader's arguments.
   unsafe { orig(sret, path, len) }
}

/// The Phoenix name of a Mana icon path, `icons/AngleBrackets.svg` to
/// `ic_mana_angle_brackets`.
fn mana_icon(path: &str) -> Option<String> {
   let name = path.strip_prefix("icons/")?.strip_suffix(".svg")?;
   Some(phoenix_themes::icon_name(name))
}

/// The icon at `path` in a fresh `Vec` from Discord's allocator.
fn copy_icon(path: &str) -> Option<Loaded> {
   let svg = ICONS
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .get(path)?
      .clone();
   copy_bytes(&svg)
}

/// `bytes` in a fresh `Vec` from Discord's allocator.
fn copy_bytes(bytes: &[u8]) -> Option<Loaded> {
   if bytes.is_empty() {
      return None;
   }
   let ptr = gpui::host_alloc(bytes.len(), 1)?;
   // SAFETY: `ptr` holds `bytes.len()` fresh bytes.
   unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
   Some(Loaded {
      cap: bytes.len(),
      ptr,
      len: bytes.len(),
   })
}

#[cfg(test)]
mod tests {
   #[test]
   fn fill_reads_the_first_hex_fill() {
      assert_eq!(
         super::fill(r##"<svg><path fill="#23a55a" d="M0"/></svg>"##),
         Some(0xFF23_A55A)
      );
      assert_eq!(super::fill(r#"<svg><path fill="red" d="M0"/></svg>"#), None);
      assert_eq!(super::fill(r##"<svg fill="#fff"/>"##), None);
      assert_eq!(super::fill("<svg/>"), None);
   }

   #[test]
   fn layers_leave_other_elements_their_opacity() {
      let svg = r##"<svg><path fill="none" fill-opacity="0.2"/><path fill="#ff0000" fill-opacity="0.5"/><path stroke="#00ff00"/></svg>"##;
      let [(lines, green), (shapes, red)] = super::layers(svg).unwrap();
      assert_eq!((green, red), (0xFF00_FF00, 0x80FF_0000));
      for layer in [lines, shapes] {
         let phoenix_runtime::IconSpec::Svg(svg) = layer else {
            panic!("a layer is an SVG");
         };
         assert!(
            svg.contains(r#"fill-opacity="0.2""#) && !svg.contains("0.5"),
            "{svg}"
         );
      }
   }
}
