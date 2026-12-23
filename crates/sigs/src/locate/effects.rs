//! Where GPUI pushes and pops an effect layer around a painted element, and
//! where the scene sits in its window.
//!
//! `paint_quad` computes the scene pointer from the window argument, and the
//! scene paints each element's effect layer through its push and pop functions.

use std::collections::{
   HashMap,
   HashSet,
};

use crate::{
   Found,
   index::{
      Func,
      Index,
      Op,
   },
   locate::{
      copies,
      paint::{
         self,
         Paints,
      },
      regs_of,
   },
   one,
};

/// What [`effects`] finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Effects {
   /// The offset of the scene in `Window`.
   pub scene: usize,
   /// `Scene::push_effect_layer(scene, &EffectLayer)`.
   pub push:  usize,
   /// `Scene::pop_effect_layer(scene)`.
   pub pop:   usize,
}

/// Locates [`Effects`].
///
/// `paint_quad` turns the window pointer into the scene pointer by an offset
/// that it uses on every path which inserts a primitive, while the window's
/// own fields are read once each. The scene's paint function is the one in
/// `src/scene.rs` that calls functions in both `discord_render_effects.rs` and
/// `discord_layer_transforms.rs`. Among those it calls, the push copies a
/// [`LAYER`]-byte `EffectLayer` to the heap, and the pop takes only the scene
/// and does not read its second argument.
pub fn effects(ix: &Index<'_>, paints: &Paints) -> Found<Effects> {
   const LAYER: usize = 0xb8;
   let quad = ix.func(paints.quad)?;
   let scene = scene_offset(ix, &quad)?;
   let scene_funcs = ix.source("src/scene.rs");
   let render = ix.source("discord_render_effects.rs");
   let transforms = ix.source("discord_layer_transforms.rs");
   let render_starts = render.iter().map(|func| func.start).collect::<HashSet<_>>();
   let transform_starts = transforms
      .iter()
      .map(|func| func.start)
      .collect::<HashSet<_>>();
   let paint_layer = scene_funcs
      .iter()
      .copied()
      .filter(|func| {
         let calls = func.calls();
         calls.iter().any(|call| render_starts.contains(call))
            && calls.iter().any(|call| transform_starts.contains(call))
      })
      .collect::<Vec<_>>();
   let paint_layer = one("scene paint layer", &paint_layer)?;
   let mut calls = paint_layer.calls();
   calls.sort_unstable();
   calls.dedup();
   let callees = calls
      .into_iter()
      .filter(|call| render_starts.contains(call))
      .filter_map(|call| ix.func(call).ok())
      .collect::<Vec<_>>();
   let push = callees
      .iter()
      .filter(|func| transform_starts.contains(&func.start) && has_copy(ix, func, LAYER))
      .map(|func| func.start)
      .collect::<Vec<_>>();
   let push = one("scene effect push", &push)?;
   let pop = callees
      .iter()
      .filter(|func| func.start != push)
      .filter(|func| paint::reads(ix, &func.steps(), 1) == (0, false))
      .map(|func| func.start)
      .collect::<Vec<_>>();
   let pop = one("scene effect pop", &pop)?;
   Ok(Effects { scene, push, pop })
}

/// The positive offset of the window that `paint_quad` adds to reach the
/// scene: the one it does more than once off the stack pointer, unlike a field
/// it points at.
fn scene_offset(ix: &Index<'_>, quad: &Func<'_>) -> Found<usize> {
   let sp = ix.isa.sp();
   let mut counts = HashMap::<usize, usize>::new();
   for step in quad.steps() {
      if let Op::Offset {
         base, offset, ..
      } = step.op
         && base != sp
         && offset >= 16
         && let Ok(offset) = usize::try_from(offset)
      {
         *counts.entry(offset).or_default() += 1;
      }
   }
   let found = counts
      .into_iter()
      .filter_map(|(offset, count)| (count > 1).then_some(offset))
      .collect::<Vec<_>>();
   one("Window scene offset", &found)
}

fn has_copy(ix: &Index<'_>, func: &Func<'_>, len: usize) -> bool {
   let steps = func.steps();
   let regs = regs_of(ix, &steps);
   copies(ix, &steps, &regs)
      .iter()
      .any(|copy| copy.len == len)
}

#[cfg(test)]
mod tests {
   use super::scene_offset;
   use crate::index::test_image::{
      BASE,
      arm64,
   };

   #[test]
   fn scene_offset_is_the_window_offset_paint_quad_adds_more_than_once() {
      let add = |rd: u32, rn: u32, imm: u32| {
         0x9100_0000 | (imm << 10) | (rn << 5) | rd
      };
      arm64(
         &[
            add(1, 0, 0xdf8),
            add(2, 0, 0xdf8),
            add(3, 0, 4),
            0xD65F_03C0,
         ],
         |ix| {
            assert_eq!(scene_offset(ix, &ix.func(BASE).unwrap()), Ok(0xdf8));
         },
      );
      arm64(&[add(1, 0, 0xdf8), add(3, 0, 4), 0xD65F_03C0], |ix| {
         assert!(scene_offset(ix, &ix.func(BASE).unwrap()).is_err());
      });
   }
}
