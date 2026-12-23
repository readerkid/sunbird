//! Where GPUI paints: `Window`'s four functions that put a glyph, an image, an
//! icon and a box into the scene. Each takes what a rule changes behind a
//! pointer, so a hook can hand it a changed copy.

use std::collections::HashMap;

use crate::{
   Found,
   index::{
      Func,
      Funcs,
      Index,
      Isa,
      Native,
      Op,
      Reg,
      Step,
      flow::{
         self,
         Val,
      },
   },
   layout,
   locate::{
      kept,
      memory_operand,
      passes_on,
      passes_on_limit,
      regs_of,
      stack_arg,
      stack_arity,
   },
   only,
};

/// What [`paints`] finds. Each is `(window, ...)`, with the pointer a rule
/// changes in the argument [`Paints::subject`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Paints {
   /// `paint_glyph(window, font_id, glyph_id, &color, x, y, size)`.
   pub glyph:     usize,
   /// `paint_image(window, &bounds, _, &corner_radii, ..)`.
   pub image:     usize,
   /// `paint_svg(window, &bounds, .., &color)`.
   pub svg:       usize,
   /// The shared scene insertion path on Win64 passes one more SVG argument.
   pub svg_ninth: bool,
   /// `paint_quad(window, &PaintQuad)`.
   pub quad:      usize,
   /// Which integer argument, counted from zero, points to the color, the
   /// corner radii, the color and the quad, in the order of the functions
   /// above. System V passes the seventh on, `paint_svg`'s color among
   /// them, on the stack.
   pub subject:   [usize; 4],
   pub shape:     QuadShape,
   /// Where `Window` keeps the scale factor `paint_quad` multiplies its
   /// bounds and corner radii by.
   pub scale:     Option<usize>,
   /// Where `Window` keeps the pointer of its stack of content masks, the
   /// bounds in pixels that clip what is painted. Its length comes after it.
   pub clips:     Option<usize>,
}

/// Where `gpui::PaintQuad`, laid out as the compiler chose, keeps what
/// `paint_quad` reads through its pointer. Read off it by [`paints`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QuadShape {
   /// `Background`, [`layout::BACKGROUND`] bytes.
   pub background:    usize,
   pub bounds:        usize,
   pub corner_radii:  usize,
   pub border_widths: usize,
   pub border_color:  usize,
   pub bytes:         usize,
}

impl QuadShape {
   /// The background's solid color, after its tag and color space words.
   #[must_use]
   pub const fn solid(&self) -> usize {
      self.background + 8
   }

   /// Whether the parts lie apart within the quad's bytes.
   fn fits(&self) -> bool {
      let mut parts = [
         (self.background, layout::BACKGROUND),
         (self.bounds, 16),
         (self.corner_radii, 16),
         (self.border_widths, 16),
         (self.border_color, 16),
      ];
      parts.sort_unstable();
      let end = parts.iter().map(|&(at, size)| at + size).max().unwrap_or(0);
      parts
         .windows(2)
         .all(|pair| pair[0].0 + pair[0].1 <= pair[1].0)
         && end <= self.bytes
         && self.bytes <= layout::PAINT_QUAD_CAP
   }
}

/// What `paint_image` says when its sprite does not fit, a string of
/// Discord's own GPUI.
const ATLAS: &[u8] = b"the atlas built no tile";

/// Locates [`Paints`].
///
/// The scene takes each kind of primitive through a copy of one generic
/// insert, so the copies call the same functions in the same order.
/// `paint_image` is the function in `window.rs` that names [`ATLAS`] and
/// calls one of them, and `paint_glyph` the other `window.rs` function that
/// calls two and keeps its font and glyph; that tells the inserts from other
/// generics `paint_image` calls.
/// `paint_svg` is the other caller of the one it shares, and `paint_quad`
/// the caller that reads a whole quad ([`quad_shape`]) through its one
/// pointer argument. What a hook replaces is decoded in each: the color or
/// corners where the function reads 16 bytes ([`subject`]), and the quad.
pub fn paints(ix: &Index<'_>) -> Found<Paints> {
   let window = ix.source("src/window.rs");
   // Discord's surface painter can also mention both the atlas and window.rs.
   // Only the image painter takes the corners through a separate pointer.
   let images = ix
      .literal(ATLAS)
      .and(&window)
      .into_iter()
      .filter_map(|image| {
         let corners = image_corners(ix, &image).ok()?;
         Some((image, corners))
      })
      .collect::<Vec<_>>();
   let (image, corners) = crate::one("paint_image", &images)?;
   let (glyph, svg, painters, svg_ninth) = painters_for(ix, image, &window)?;
   let quads = painters
      .iter()
      .copied()
      .filter_map(|func| {
         let steps = func.steps();
         let read = (1..8)
            .filter(|&index| reads(ix, &steps, index) != (0, false))
            .collect::<Vec<_>>();
         let index = crate::one("quad", &read).ok()?;
         let (shape, scale) = quad_shape(ix, &func, ix.isa.arg(index)?).ok()?;
         Some((func, index, shape, scale))
      })
      .collect::<Vec<_>>();
   let (quad, quad_arg, shape, scale) = crate::one("paint_quad", &quads)?;
   passes_on_limit(ix, &svg, if svg_ninth { 9 } else { 8 })?;
   for func in [&glyph, &image, &quad] {
      passes_on(ix, func)?;
   }
   let subject = [
      subject(ix, &glyph.steps(), "paint_glyph's color")?,
      corners,
      subject(ix, &svg.steps(), "paint_svg's color")?,
      quad_arg,
   ];
   Ok(Paints {
      glyph: glyph.start,
      image: image.start,
      svg: svg.start,
      svg_ninth,
      quad: quad.start,
      subject,
      shape,
      scale,
      clips: only(clips(ix, &quad), "window content masks").ok(),
   })
}

/// Some Windows builds share one scene insertion function across all
/// primitives. The SVG painter is called from `elements/svg.rs` and uses
/// two insertions. Glyphs are reached through `elements/text.rs` and use
/// the same window content mask. Their colors are the only standalone
/// 16-byte arguments. The quad is checked separately by its full shape.
fn scene_painters<'ix>(
   ix: &'ix Index<'ix>,
   image: Func<'ix>,
) -> Found<(Func<'ix>, Func<'ix>, Funcs<'ix>, bool)> {
   let svgs = ix
      .source("elements/svg.rs")
      .iter()
      .flat_map(Func::calls)
      .filter_map(|at| ix.func(at).ok())
      .filter(|svg| stack_arity(ix, svg) == Some(9))
      .filter(|svg| subject(ix, &svg.steps(), "SVG color") == Ok(7))
      .map(|svg| svg.start)
      .collect::<Vec<_>>();
   let svg = ix.func(only(svgs, "SVG painter")?)?;
   let mask = only(clips(ix, &svg), "SVG window mask")?;
   let calls = svg.calls();
   let image_calls = image.calls();
   let shared = calls
      .iter()
      .copied()
      .filter(|addr| {
         image_calls.contains(addr) && calls.iter().filter(|&at| at == addr).count() == 2
      })
      .filter_map(|addr| ix.func(addr).ok())
      .filter(|func| func.calls().len() >= 8)
      .map(|func| func.start)
      .collect::<Vec<_>>();
   let insert = ix.func(only(shared, "shared scene insertion")?)?;
   let text = ix.source("elements/text.rs");
   let painters = insert
      .callers()
      .filter(|func| clips(ix, func).contains(&mask));
   let glyphs = painters
      .iter()
      .copied()
      .filter(|func| stack_arity(ix, func) == Some(7))
      .filter(|func| subject(ix, &func.steps(), "glyph color") == Ok(6))
      .filter(|func| {
         func.callers().iter().any(|caller| {
            caller
               .callers()
               .iter()
               .any(|parent| text.iter().any(|t| t.start == parent.start))
         })
      })
      .collect::<Vec<_>>();
   Ok((crate::one("paint_glyph", &glyphs)?, svg, painters, true))
}

fn painters_for<'ix>(
   ix: &'ix Index<'ix>,
   image: Func<'ix>,
   window: &Funcs<'ix>,
) -> Found<(Func<'ix>, Func<'ix>, Funcs<'ix>, bool)> {
   const HEAD: usize = 24;
   let mut calls = image.calls();
   calls.sort_unstable();
   calls.dedup();
   let found = calls
      .into_iter()
      .filter_map(|call| copies(ix, &ix.func(call).ok()?).filter(|copies| copies.len() >= 4))
      .filter_map(|inserts| {
         let glyph = window
            .iter()
            .copied()
            .filter(|func| {
               func.start != image.start
                  && inserted(func, &inserts).len() == 2
                  && kept(ix, func, ix.isa.int_arg(1, 2), HEAD)
                  && kept(ix, func, ix.isa.int_arg(2, 2), HEAD)
            })
            .collect::<Vec<_>>();
         Some((inserts, crate::one("paint_glyph", &glyph).ok()?))
      })
      .collect::<Vec<_>>();
   if found.is_empty() && matches!(ix.isa, Isa::X86_64 { win64: true }) {
      return scene_painters(ix, image);
   }
   let [(ref inserts, glyph)] = found[..] else {
      return Err(format!(
         "paint_image and paint_glyph share {} inserts",
         found.len()
      ));
   };
   let painters = inserts.callers();
   let shared = inserted(&glyph, inserts);
   let svg = painters
      .iter()
      .copied()
      .filter(|func| func.start != glyph.start)
      .filter(|func| matches!(inserted(func, inserts)[..], [one] if shared.contains(&one)))
      .collect::<Vec<_>>();
   Ok((glyph, crate::one("paint_svg", &svg)?, painters, false))
}

/// The arguments of `paint_image` needed to paint the picture again.
#[cfg(x86_desktop)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Picture {
   /// The flag that paints the picture in grayscale.
   pub gray:   usize,
   /// The two `&Bounds` it is painted within: what shows of it, and all of it.
   pub bounds: [usize; 2],
   /// Its `Arc<RenderImage>`, which the function takes.
   pub image:  usize,
}

/// The arguments of `paint_image`, at `image`.
///
/// The flag is the one it reads a byte of, and of the two left beside the
/// window, the bounds and the corners, it reads through the picture but not
/// through the frame number.
#[cfg(x86_desktop)]
pub fn picture(ix: &Index<'_>, image: usize) -> Found<Picture> {
   let image = ix.func(image)?;
   let steps = image.steps();
   let bounds = (1..8)
      .filter(|&index| reads(ix, &steps, index) == (u16::MAX, true))
      .collect::<Vec<_>>();
   let bounds: [usize; 2] = bounds
      .try_into()
      .map_err(|found| format!("paint_image's bounds are arguments {found:?}"))?;
   let regs = regs_of(ix, &steps);
   let bytes = steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         match step.op {
            Op::Load {
               base,
               offset,
               size: 1,
               ..
            } => {
               match regs[at][usize::from(base)] {
                  Val::Stack(slot) => stack_arg(ix, slot + offset),
                  _ => None,
               }
            },
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   let gray = only(bytes, "paint_image's gray flag")?;
   let corners = image_corners(ix, &image)?;
   let pictures = (1..gray)
      .filter(|index| !bounds.contains(index) && *index != corners)
      .filter(|&index| reads(ix, &steps, index) != (0, false))
      .collect::<Vec<_>>();
   Ok(Picture {
      gray,
      bounds,
      image: crate::one("paint_image's picture", &pictures)?,
   })
}

/// The window's content masks. Check that the neighboring length and pointer
/// actually address the last 16-byte bounds before trusting this stack.
fn clips(ix: &Index<'_>, quad: &Func<'_>) -> Vec<usize> {
   let Some(window) = ix.isa.arg(0) else {
      return Vec::new();
   };
   let steps = quad.steps();
   let mut loads = HashMap::new();
   let mut found = Vec::new();
   let mut next = 0;
   flow::follow(ix.isa, &steps, window, |step, holds| {
      next += 1;
      let Op::Load {
         base,
         reg,
         offset,
         size: 8,
      } = step.op
      else {
         return;
      };
      let Ok(at) = usize::try_from(offset) else {
         return;
      };
      if !holds(base) {
         return;
      }
      loads.insert(at, (next, reg));
      if let Some(&(start, len)) = loads.get(&(at + 8))
         && steps[start..next]
            .iter()
            .all(|s| s.writes & (1 << len) == 0 && !matches!(s.op, Op::Call(_)))
         && reads_last_mask(ix, &steps[next..], reg, len)
      {
         found.push(at);
      }
   });
   found.sort_unstable();
   found.dedup();
   found
}

fn reads_last_mask(ix: &Index<'_>, tail: &[Step], ptr: Reg, len: Reg) -> bool {
   use iced_x86::{
      Decoder,
      DecoderOptions,
      Mnemonic,
   };
   let [scale, read, ..] = tail else {
      return false;
   };
   match scale.native {
      Native::X86(Mnemonic::Shl) => {
         let decode = |step: &Step| {
            let bytes = ix.image.read(step.at, usize::from(step.len))?;
            Some(Decoder::new(64, bytes, DecoderOptions::NONE).decode())
         };
         let (Some(shift), Some(load)) = (decode(scale), decode(read)) else {
            return false;
         };
         shift.op0_register().number() == usize::from(len)
            && shift.try_immediate(1).ok() == Some(4)
            && load.mnemonic() == Mnemonic::Movsd
            && load.memory_base().number() == usize::from(ptr)
            && load.memory_index().number() == usize::from(len)
            && load.memory_index_scale() == 1
            && load.memory_displacement64().cast_signed() == -16
      },
      Native::Arm64(_) => {
         // add end, ptr, len, lsl #4; ldur dN, [end, #-16]
         let Some(add) = ix.image.read_u32(scale.at) else {
            return false;
         };
         add & !31 == 0x8B00_1000 | (u32::from(len) << 16) | (u32::from(ptr) << 5)
            && ix
               .image
               .read_u32(read.at)
               .is_some_and(|load| load & !31 == 0xFC5F_0000 | ((add & 31) << 5))
      },
      _ => false,
   }
}

/// On Windows 2.0.101989 a second path through the corner clamp appears
/// after an early return. The fast path passes its corners to a helper
/// which calls the clamp itself. Verify the two bounds, the forwarded
/// 16-byte argument and the arity before using this shape.
fn image_corners(ix: &Index<'_>, image: &Func<'_>) -> Found<usize> {
   let steps = image.steps();
   let corners = subject(ix, &steps, "paint_image's corners");
   if corners.is_ok()
      || !matches!(ix.isa, Isa::X86_64 { win64: true })
      || stack_arity(ix, image) != Some(7)
      || reads(ix, &steps, 3) != (0, false)
      || !(1..=2).all(|index| reads(ix, &steps, index) == (u16::MAX, true))
   {
      return corners;
   }
   let (Some(arg), Some(next)) = (ix.isa.arg(3), ix.isa.arg(2)) else {
      return corners;
   };
   let mut forwarded = false;
   flow::follow(ix.isa, &steps, arg, |step, holds| {
      if let Op::Call(target) = step.op
         && holds(next)
         && let Ok(helper) = ix.func(target)
         && reads_through(ix, &helper.steps(), next, true) == (u16::MAX, false)
      {
         forwarded = true;
      }
   });
   if forwarded { Ok(3) } else { corners }
}

/// The pointer a rule changes in a paint function: the one argument through
/// which it, or a function it hands it to, reads exactly the 16 bytes of an
/// `Hsla` or a set of corners. Bounds and a matrix lead to more ([`reads`]).
fn subject(ix: &Index<'_>, steps: &[Step], what: &str) -> Found<usize> {
   let found = (1..8)
      .filter(|&index| reads(ix, steps, index) == (u16::MAX, false))
      .collect::<Vec<_>>();
   crate::one(what, &found)
}

/// What `steps` read through integer argument `index`: which of its first 16
/// bytes, a bit each, and whether it leads to more than a color or corners:
/// they read past those, or add its last two floats, the size of bounds, to
/// others. Arguments past the registers are on the stack.
pub(super) fn reads(ix: &Index<'_>, steps: &[Step], index: usize) -> (u16, bool) {
   if let Some(arg) = ix.isa.arg(index) {
      return reads_through(ix, steps, arg, true);
   }
   let regs = regs_of(ix, steps);
   steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         let Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } = step.op
         else {
            return None;
         };
         let Val::Stack(slot) = regs[at][usize::from(base)] else {
            return None;
         };
         (stack_arg(ix, slot + offset) == Some(index))
            .then(|| reads_through(ix, &steps[at + 1..], reg, true))
      })
      .fold((0, false), |(within, past), read| {
         (within | read.0, past || read.1)
      })
}

/// What `steps` read through `arg`, a register holding it, and, when
/// `callees`, a function they hand it to.
fn reads_through(ix: &Index<'_>, steps: &[Step], arg: Reg, callees: bool) -> (u16, bool) {
   let (mut within, mut past, mut held) = (0u16, false, Held::default());
   flow::follow(ix.isa, steps, arg, |step, holds| {
      if callees
         && let Op::Call(callee) = step.op
         && let Ok(callee) = ix.func(callee)
      {
         let steps = callee.steps();
         for arg in (0..8)
            .filter_map(|index| ix.isa.arg(index))
            .filter(|&arg| holds(arg))
         {
            let (them, beyond) = reads_through(ix, &steps, arg, false);
            within |= them;
            past |= beyond;
         }
      }
      let mut read = |offset: isize, size: usize| {
         match usize::try_from(offset) {
            Ok(at) if at + size <= 16 => within |= (u16::MAX >> (16 - size)) << at,
            _ => past = true,
         }
      };
      match step.op {
         Op::Load {
            base, offset, size, ..
         } if holds(base) => read(offset, size.into()),
         Op::LoadPair {
            base, offset, size, ..
         } if holds(base) => {
            read(offset, 2 * usize::from(size));
         },
         _ => {},
      }
      if let Some(float) = float(ix, step) {
         if let Some((base, offset, size)) = float.read()
            && holds(base)
         {
            read(offset, size);
         }
         if let Float::Add { a, b, .. } = float {
            past |= matches!(b, Operand::Mem { base, offset: 8 | 12, size: 4 } if holds(base));
            past |= [a, b]
               .iter()
               .any(|&half| held.field(half, 8, holds) == Some(8));
         }
         held.apply(&float, holds);
      }
   });
   (within, past)
}

/// Reads [`QuadShape`] off `paint_quad`, which turns the quad into the
/// scene's own. It snaps the bounds by their origin and their far corner,
/// the origin plus the size; scales the corner radii, as one vector or a
/// float at a time by something other than what fades; keeps a border width
/// of zero at zero, so tests each against zero; reads the background's tag
/// and color space as one word; and fades the background's solid color and
/// the border color by the element's opacity, both alphas by one multiplier.
/// Floats pass through the stack on x86. The parts must not overlap.
fn quad_shape(ix: &Index<'_>, quad: &Func<'_>, arg: Reg) -> Found<(QuadShape, Option<usize>)> {
   /// An `Hsla`'s alpha, and the solid color's in a `Background`.
   const ALPHA: usize = 12;
   let mut held = Held::default();
   let (mut sums, mut addends, mut pairs, mut scaled, mut zeroed, mut products, mut words) =
      <(Vec<_>, Vec<_>, Vec<_>, Vec<_>, Vec<_>, Vec<_>, Vec<_>)>::default();
   let mut bytes = 0;
   flow::follow(ix.isa, &quad.steps(), arg, |step, through| {
      match step.op {
         Op::Load {
            base, offset, size, ..
         } if through(base) => {
            if let Ok(at) = usize::try_from(offset) {
               bytes = bytes.max(at + usize::from(size));
               if size == 8 {
                  words.push(at);
               }
            }
         },
         Op::Store { base, offset, .. } => {
            held.spills.remove(&(base, offset));
         },
         _ => {},
      }
      let Some(float) = float(ix, step) else {
         return;
      };
      if let Some((base, offset, size)) = float.read()
         && through(base)
         && let Ok(at) = usize::try_from(offset)
      {
         bytes = bytes.max(at + size);
         pairs.extend((size == 8).then_some(at));
      }
      products.extend(held.products(&float, through));
      let field = |operand, size| held.field(operand, size, through);
      match float {
         Float::Add { a, b, .. } => {
            match (field(a, 8), field(b, 8)) {
               (Some(first), Some(second)) if first.abs_diff(second) == 8 => {
                  sums.push(first.min(second));
               },
               (Some(half), None) | (None, Some(half)) => addends.push(half),
               _ => {},
            }
         },
         Float::Mul { a, lanes: true, .. } => scaled.extend(field(a, 16)),
         Float::Cmp(a, b) if held.zero(b) => zeroed.extend(field(a, 4)),
         Float::Cmp(a, b) if held.zero(a) => zeroed.extend(field(b, 4)),
         _ => {},
      }
      held.apply(&float, through);
   });
   let background = only(words, "PaintQuad background")?;
   let solid = background + 8 + ALPHA;
   let gradient = background..background + layout::BACKGROUND;
   let fades = |by: Source| products.contains(&(by, solid));
   let border_color = products
      .iter()
      .filter(|&&(by, at)| fades(by) && !gradient.contains(&at))
      .filter_map(|&(_, at)| at.checked_sub(ALPHA))
      .collect();
   scaled.extend(
      products
         .iter()
         .filter(|&&(by, _)| !fades(by))
         .map(|&(_, at)| at),
   );
   let sides = zeroed
      .iter()
      .copied()
      .filter(|&at| (1..4).all(|side| zeroed.contains(&(at + 4 * side))))
      .collect();
   let bounds = only(bounds(sums, &addends, &pairs), "PaintQuad bounds")?;
   let scale = window_scale(ix, &products, bounds)?;
   let border_widths = only(sides, "PaintQuad border widths")?;
   scaled.retain(|&at| {
      [bounds, border_widths]
         .iter()
         .all(|&part| !(part..part + 16).contains(&at))
         && !gradient.contains(&at)
   });
   let corner_radii = scaled
      .iter()
      .min()
      .copied()
      .filter(|&corners| scaled.iter().all(|&at| at < corners + 16))
      .ok_or_else(|| format!("PaintQuad corner radii are no one set: {scaled:x?}"))?;
   let shape = QuadShape {
      background,
      bounds,
      corner_radii,
      border_widths,
      border_color: only(border_color, "PaintQuad border color")?,
      bytes,
   };
   if !shape.fits() {
      return Err(format!(
         "{quad:?} reads a quad of overlapping parts: {shape:x?}"
      ));
   }
   Ok((shape, scale))
}

/// The window field that scales the quad's bounds, if one does.
fn window_scale(
   ix: &Index<'_>,
   products: &[(Source, usize)],
   bounds: usize,
) -> Found<Option<usize>> {
   let window = ix.isa.arg(0);
   let mut fields = products
      .iter()
      .filter_map(|&(by, at)| match by {
         Source::Memory(Operand::Mem {
            base,
            offset,
            size: 4,
         }) if window == Some(base) && (bounds..bounds + 16).contains(&at) => {
            usize::try_from(offset).ok()
         },
         _ => None,
      })
      .collect::<Vec<_>>();
   fields.sort_unstable();
   fields.dedup();
   match *fields {
      [] => Ok(None),
      [at] => Ok(Some(at)),
      _ => Err(format!("PaintQuad is scaled by several window fields: {fields:x?}")),
   }
}

/// The bounds, the origin of the `sums` of two of its 8-byte fields, or,
/// where Windows builds the origin lane by lane and adds the size to it, so
/// that there are none, 8 bytes before an 8-byte field added to something
/// where the quad is read 8 bytes at a time too.
fn bounds(sums: Vec<usize>, addends: &[usize], pairs: &[usize]) -> Vec<usize> {
   if !sums.is_empty() {
      return sums;
   }
   let mut found = addends
      .iter()
      .filter_map(|&size| size.checked_sub(8).filter(|origin| pairs.contains(origin)))
      .collect::<Vec<_>>();
   found.sort_unstable();
   found.dedup();
   found
}

/// What a function's float registers and the stack slots it spills them to
/// hold: a field of what a pointer leads to, as its offset and width, or zero,
/// and where each 4-byte lane came from.
struct Held {
   fields: [Option<(usize, usize)>; 32],
   zeros:  u32,
   spills: HashMap<(Reg, isize), (usize, usize)>,
   lanes:  [[Source; 4]; 32],
   kept:   HashMap<(Reg, isize), [Source; 4]>,
   next:   usize,
}

/// Where a float lane came from. Windows 2498 fades the border color's alpha
/// in a lane beside three corner radii, so the multiplier is told by lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
   /// The 4-byte field at this offset of what the pointer leads to.
   Field(usize),
   /// What one instruction computed, numbered in order.
   Value(usize),
   /// Other memory.
   Memory(Operand),
}

impl Default for Held {
   fn default() -> Self {
      Self {
         fields: [None; 32],
         zeros:  0,
         spills: HashMap::new(),
         lanes:  std::array::from_fn(|reg| {
            std::array::from_fn(|lane| Source::Value(reg * 4 + lane))
         }),
         kept:   HashMap::new(),
         next:   32 * 4,
      }
   }
}

impl Held {
   /// The fields `float` multiplies, each with what it multiplies it by.
   fn products(&self, float: &Float, through: &dyn Fn(Reg) -> bool) -> Vec<(Source, usize)> {
      let (a, b) = match *float {
         Float::Mul {
            a, b, lanes: false, ..
         } => {
            let field = |operand| self.field(operand, 4, through);
            let source = |operand| self.lanes(operand, through)[0];
            return match (field(a), field(b)) {
               (Some(at), None) => vec![(source(b), at)],
               (None, Some(at)) => vec![(source(a), at)],
               _ => Vec::new(),
            };
         },
         Float::MulLanes { a, b, .. } => (a, b),
         _ => return Vec::new(),
      };
      self
         .lanes(a, through)
         .into_iter()
         .zip(self.lanes(b, through))
         .filter_map(|lanes| {
            match lanes {
               (Source::Field(_), Source::Field(_)) => None,
               (Source::Field(at), by) | (by, Source::Field(at)) => Some((by, at)),
               _ => None,
            }
         })
         .collect()
   }

   /// Where each lane of `operand` came from.
   fn lanes(&self, operand: Operand, through: &dyn Fn(Reg) -> bool) -> [Source; 4] {
      match operand {
         Operand::Reg(reg) => self.lanes[usize::from(reg)],
         Operand::Mem { base, offset, .. } if through(base) => {
            std::array::from_fn(|lane| {
               usize::try_from(offset)
                  .map_or(Source::Memory(operand), |at| Source::Field(at + 4 * lane))
            })
         },
         _ => [Source::Memory(operand); 4],
      }
   }

   /// Gives every lane of `reg` a new value.
   fn renew(&mut self, reg: Reg) {
      for lane in &mut self.lanes[usize::from(reg)] {
         *lane = Source::Value(self.next);
         self.next += 1;
      }
   }

   /// The offset of the `size`-byte field `operand` holds, `through` telling
   /// which registers point to the quad.
   fn field(&self, operand: Operand, size: usize, through: &dyn Fn(Reg) -> bool) -> Option<usize> {
      match operand {
         Operand::Reg(reg) => self.fields[usize::from(reg)],
         Operand::Mem { base, offset, size } if through(base) => {
            Some((usize::try_from(offset).ok()?, size))
         },
         Operand::Mem { base, offset, .. } => self.spills.get(&(base, offset)).copied(),
         Operand::Zero | Operand::Global => None,
      }
      .and_then(|(at, width)| (width == size).then_some(at))
   }

   const fn zero(&self, operand: Operand) -> bool {
      match operand {
         Operand::Reg(reg) => self.zeros & 1 << reg != 0,
         Operand::Zero => true,
         Operand::Mem { .. } | Operand::Global => false,
      }
   }

   fn set(&mut self, reg: Reg, field: Option<(usize, usize)>, zero: bool) {
      self.fields[usize::from(reg)] = field;
      self.zeros = self.zeros & !(1 << reg) | u32::from(zero) << reg;
   }

   /// What `float` leaves in the registers and slots it writes.
   fn apply(&mut self, float: &Float, through: &dyn Fn(Reg) -> bool) {
      match *float {
         Float::Load(ref load) => {
            for (index, &reg) in load.regs.iter().enumerate() {
               let slot = load.offset + (index * load.size).cast_signed();
               let field = if through(load.base) {
                  usize::try_from(slot).ok().map(|at| (at, load.size))
               } else {
                  self.spills.get(&(load.base, slot)).copied()
               };
               self.set(reg, field, false);
               self.renew(reg);
               let lanes = &mut self.lanes[usize::from(reg)];
               if let Some((at, size)) = field {
                  for (lane, source) in lanes.iter_mut().enumerate().take(size / 4) {
                     *source = Source::Field(at + 4 * lane);
                  }
               } else if let Some(&kept) = self.kept.get(&(load.base, slot)) {
                  *lanes = kept;
               } else if load.size == 4 {
                  *lanes = [Source::Memory(Operand::Mem {
                     base:   load.base,
                     offset: slot,
                     size:   4,
                  }); 4];
               }
            }
         },
         Float::Spill { reg, base, offset } => {
            match self.fields[usize::from(reg)] {
               Some(field) => self.spills.insert((base, offset), field),
               None => self.spills.remove(&(base, offset)),
            };
            self.kept.insert((base, offset), self.lanes[usize::from(reg)]);
         },
         Float::Copy { dst, src } => {
            self.set(
               dst,
               self.fields[usize::from(src)],
               self.zero(Operand::Reg(src)),
            );
            self.lanes[usize::from(dst)] = self.lanes[usize::from(src)];
         },
         Float::Shuffle { dst, picks } => {
            self.set(dst, None, false);
            self.lanes[usize::from(dst)] =
               picks.map(|(reg, lane)| self.lanes[usize::from(reg)][usize::from(lane)]);
         },
         Float::Zero(dst) => {
            self.set(dst, None, true);
            self.renew(dst);
         },
         Float::Add { dst, .. }
         | Float::Mul { dst, .. }
         | Float::MulLanes { dst, .. }
         | Float::Write(dst) => {
            self.set(dst, None, false);
            self.renew(dst);
         },
         Float::Cmp(..) => {},
      }
   }
}

/// The copies of `inserts` that `func` calls, each once.
fn inserted(func: &Func<'_>, inserts: &Funcs<'_>) -> Vec<usize> {
   let mut calls = func.calls();
   calls.retain(|&call| inserts.iter().any(|insert| insert.start == call));
   calls.sort_unstable();
   calls.dedup();
   calls
}

/// The functions that call what `insert` calls, in its order, when it calls
/// enough to tell, after any calls of their own first: on Windows the copy
/// for a large primitive copies it in before. Only callers of its least
/// called callee are decoded.
fn copies<'ix>(ix: &'ix Index<'ix>, insert: &Func<'ix>) -> Option<Funcs<'ix>> {
   const ENOUGH: usize = 8;
   let body = insert.calls();
   if body.len() < ENOUGH {
      return None;
   }
   let rarest = body
      .iter()
      .map(|&callee| (ix.call_sites(callee).len(), callee))
      .filter(|&(sites, _)| sites > 0)
      .min()?
      .1;
   Some(
      ix.func(rarest)
         .ok()?
         .callers()
         .filter(|func| func.calls().ends_with(&body)),
   )
}

/// A float instruction, as far as reading what a paint function's pointers
/// point to needs. `Op` has arm64's float loads but no float arithmetic, so
/// each ISA decodes the rest itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Float {
   Load(FloatLoad),
   /// `[base + offset] = reg`.
   Spill {
      reg:    Reg,
      base:   Reg,
      offset: isize,
   },
   Copy {
      dst: Reg,
      src: Reg,
   },
   Zero(Reg),
   /// `dst = a + b`, lane by lane.
   Add {
      dst: Reg,
      a:   Operand,
      b:   Operand,
   },
   /// `dst = a * b`, of one float, or of every lane of `a` by one of `b`.
   Mul {
      dst:   Reg,
      a:     Operand,
      b:     Operand,
      lanes: bool,
   },
   /// `dst = a * b`, lane by lane.
   MulLanes {
      dst: Reg,
      a:   Operand,
      b:   Operand,
   },
   /// `dst`'s lanes taken from these lanes of these registers.
   Shuffle {
      dst:   Reg,
      picks: [(Reg, u8); 4],
   },
   /// Flags from comparing `a` with `b`.
   Cmp(Operand, Operand),
   /// Writes `reg` some other way.
   Write(Reg),
}

/// A float register, or `size` bytes of memory at `base` plus `offset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operand {
   Reg(Reg),
   Mem {
      base:   Reg,
      offset: isize,
      size:   usize,
   },
   Zero,
   /// Memory at a fixed address.
   Global,
}

impl Float {
   /// `(base, offset, size)` of the memory it reads.
   const fn read(&self) -> Option<(Reg, isize, usize)> {
      match *self {
         Self::Load(ref load) => Some((load.base, load.offset, load.regs.len() * load.size)),
         Self::Add { b, .. }
         | Self::Mul { b, .. }
         | Self::MulLanes { b, .. }
         | Self::Cmp(_, b) => {
            match b {
               Operand::Mem { base, offset, size } => Some((base, offset, size)),
               _ => None,
            }
         },
         _ => None,
      }
   }
}

/// `step` as a [`Float`], if it is one.
pub(super) fn float(ix: &Index<'_>, step: &Step) -> Option<Float> {
   let load = |regs, base, offset, size: u8| {
      Some(Float::Load(FloatLoad {
         regs,
         base,
         offset,
         size: size.into(),
      }))
   };
   match step.native {
      Native::X86(_) => x86_float(ix, step),
      Native::Arm64(_) => {
         match step.op {
            Op::VecLoad {
               reg,
               base,
               offset,
               size,
            } => load(vec![reg], base, offset, size),
            Op::VecLoadPair {
               regs,
               base,
               offset,
               size,
            } => load(regs.to_vec(), base, offset, size),
            _ => ix.image.read_u32(step.at).and_then(arm64_float),
         }
      },
      Native::Thumb(_) => None,
   }
}

fn arm64_float(word: u32) -> Option<Float> {
   let reg = |at: u32| ((word >> at) & 31) as Reg;
   let (dst, a, b) = (reg(0), Operand::Reg(reg(5)), Operand::Reg(reg(16)));
   Some(if word & 0xFFE0_FC00 == 0x0E20_D400 {
      Float::Add { dst, a, b }
   } else if word & 0xFFC0_F400 == 0x4F80_9000 {
      Float::Mul {
         dst,
         a,
         b,
         lanes: true,
      }
   } else if word & 0xFFFF_FC1F == 0x1E20_2008 {
      Float::Cmp(a, Operand::Zero)
   } else if word & 0xFFE0_FC00 == 0x1E20_0800 {
      Float::Mul {
         dst,
         a,
         b,
         lanes: false,
      }
   } else if word & 0xBFE0_FC00 == 0x0EA0_1C00 && a == b || word & 0xFFFF_FC00 == 0x1E20_4000 {
      Float::Copy { dst, src: reg(5) }
   } else if writes_float(word) {
      Float::Write(dst)
   } else {
      return None;
   })
}

/// An SSE instruction on `xmm` registers.
fn x86_float(ix: &Index<'_>, step: &Step) -> Option<Float> {
   use iced_x86::{
      Decoder,
      DecoderOptions,
      Mnemonic,
      OpKind,
   };
   let code = ix.image.read(step.at, usize::from(step.len))?;
   let insn = Decoder::new(64, code, DecoderOptions::NONE).decode();
   let operand = |index| {
      match insn.op_kind(index) {
         OpKind::Register => {
            let reg = insn.op_register(index);
            reg.is_xmm()
               .then(|| Some(Operand::Reg(Reg::try_from(reg.number()).ok()?)))?
         },
         OpKind::Memory if insn.is_ip_rel_memory_operand() => Some(Operand::Global),
         OpKind::Memory => {
            memory_operand(&insn).map(|(base, offset, size)| Operand::Mem { base, offset, size })
         },
         _ => None,
      }
   };
   let moves = matches!(
      insn.mnemonic(),
      Mnemonic::Movss
         | Mnemonic::Movsd
         | Mnemonic::Movd
         | Mnemonic::Movq
         | Mnemonic::Movlps
         | Mnemonic::Movups
         | Mnemonic::Movaps
         | Mnemonic::Movupd
         | Mnemonic::Movapd
         | Mnemonic::Movdqu
         | Mnemonic::Movdqa
   );
   let (a, b) = (operand(0), operand(1));
   Some(match (insn.mnemonic(), a?, b) {
      (_, Operand::Mem { base, offset, .. }, Some(Operand::Reg(reg))) if moves => {
         Float::Spill { reg, base, offset }
      },
      (_, Operand::Mem { .. } | Operand::Zero | Operand::Global, _) => return None,
      (_, Operand::Reg(reg), Some(Operand::Mem { base, offset, size })) if moves => {
         Float::Load(FloatLoad {
            regs: vec![reg],
            base,
            offset,
            size,
         })
      },
      (
         Mnemonic::Movups | Mnemonic::Movaps | Mnemonic::Movdqa,
         Operand::Reg(dst),
         Some(Operand::Reg(src)),
      ) => Float::Copy { dst, src },
      (Mnemonic::Xorps | Mnemonic::Xorpd | Mnemonic::Pxor, Operand::Reg(dst), _) if a == b => {
         Float::Zero(dst)
      },
      (Mnemonic::Addss, ..) if !matches!(ix.isa, Isa::X86_64 { win64: true }) => return None,
      (Mnemonic::Addps | Mnemonic::Addss, Operand::Reg(dst), Some(b)) => {
         Float::Add {
            dst,
            a: Operand::Reg(dst),
            b,
         }
      },
      (Mnemonic::Mulss, Operand::Reg(dst), Some(b)) => {
         Float::Mul {
            dst,
            a: Operand::Reg(dst),
            b,
            lanes: false,
         }
      },
      (Mnemonic::Mulps, Operand::Reg(dst), Some(b)) => {
         Float::MulLanes {
            dst,
            a: Operand::Reg(dst),
            b,
         }
      },
      (mnemonic, Operand::Reg(dst), Some(Operand::Reg(src))) if shuffle(mnemonic).is_some() => {
         let picks = shuffle(mnemonic)?;
         let imm = insn.immediate8();
         Float::Shuffle {
            dst,
            picks: std::array::from_fn(|lane| {
               let (from_src, pick) = picks[lane];
               let pick = pick.unwrap_or((imm >> (2 * lane)) & 3);
               (if from_src { src } else { dst }, pick)
            }),
         }
      },
      (Mnemonic::Ucomiss | Mnemonic::Comiss, a, Some(b)) => Float::Cmp(a, b),
      (_, Operand::Reg(dst), _) => Float::Write(dst),
   })
}

/// For each lane of an SSE shuffle's result, whether it comes from the source
/// rather than the destination, and which lane, `None` for `shufps`'s
/// immediate.
const fn shuffle(mnemonic: iced_x86::Mnemonic) -> Option<[(bool, Option<u8>); 4]> {
   use iced_x86::Mnemonic;
   let (dst, src) = (false, true);
   Some(match mnemonic {
      Mnemonic::Shufps => [(dst, None), (dst, None), (src, None), (src, None)],
      Mnemonic::Unpcklps => [(dst, Some(0)), (src, Some(0)), (dst, Some(1)), (src, Some(1))],
      Mnemonic::Movlhps => [(dst, Some(0)), (dst, Some(1)), (src, Some(0)), (src, Some(1))],
      Mnemonic::Movsd => [(src, Some(0)), (src, Some(1)), (dst, Some(2)), (dst, Some(3))],
      Mnemonic::Movsldup => [(src, Some(0)), (src, Some(0)), (src, Some(2)), (src, Some(2))],
      Mnemonic::Movshdup => [(src, Some(1)), (src, Some(1)), (src, Some(3)), (src, Some(3))],
      _ => return None,
   })
}

/// An `ldr`, `ldur` or `ldp` into `s`, `d` or `q` registers: `size` bytes
/// each into `regs` from `base` plus `offset`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FloatLoad {
   pub(super) regs:   Vec<Reg>,
   pub(super) base:   Reg,
   pub(super) offset: isize,
   pub(super) size:   usize,
}

/// Whether the instruction writes the SIMD and FP register its low five bits
/// name: data processing other than a compare, or a load.
const fn writes_float(word: u32) -> bool {
   let compare = word & 0xFF20_FC07 == 0x1E20_2000 || word & 0xFF20_0C00 == 0x1E20_0400;
   let processing = word & 0x0E00_0000 == 0x0E00_0000 && !compare;
   let load = word & 0x0E00_0000 == 0x0C00_0000 && word & 0x0040_0000 != 0;
   processing || load
}

#[cfg(test)]
mod tests {
   use super::{
      reads,
      subject,
   };
   use crate::index::{
      Index,
      Isa,
      test_image::{
         BASE,
         arm64,
         macho,
      },
   };

   #[test]
   fn scalar_bounds_do_not_count_as_corners() {
      // Read x and y and add width and height separately, beside a color.
      let image = macho(
         vec![
            0xF3, 0x0F, 0x10, 0x02, // movss xmm0, [rdx]
            0xF3, 0x0F, 0x10, 0x4A, 0x04, // movss xmm1, [rdx + 4]
            0xF3, 0x0F, 0x58, 0x42, 0x08, // addss xmm0, [rdx + 8]
            0xF3, 0x0F, 0x58, 0x4A, 0x0C, // addss xmm1, [rdx + 12]
            0x41, 0x0F, 0x10, 0x10, // movups xmm2, [r8]
            0xC3,
         ],
         &[1],
      );
      let ix = Index::new(&image, Isa::X86_64 { win64: true });
      let steps = ix.func(BASE).expect("one painter").steps();
      assert_eq!(reads(&ix, &steps, 1), (u16::MAX, true));
      assert_eq!(subject(&ix, &steps, "color"), Ok(2));
   }

   #[test]
   fn the_subject_is_the_one_color_or_corners() {
      let subject = |words: &[u32]| {
         arm64(words, |ix| {
            subject(ix, &ix.func(BASE).unwrap().steps(), "color")
         })
      };
      // ldp d0, d1, [x1]; fadd.2s v1, v1, v0; ldr q2, [x2]; ret
      assert_eq!(
         subject(&[0x6D40_0420, 0x0E20_D421, 0x3DC0_0042, 0xD65F_03C0]),
         Ok(2)
      );
      // ldr q0, [x1]; ldr q1, [x2]; ret
      assert!(subject(&[0x3DC0_0020, 0x3DC0_0041, 0xD65F_03C0]).is_err());
   }
}
