//! The bottom layers that stay as they are while layers above them move: composited once and
//! kept, so the next frames start from them instead of blending every layer again.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use effectcraft_project::Layer;

use super::held::Walk;
use super::{KeyHasher, mask_motion_blur, reads_comp_scene};
use crate::eval::EvalCtx;
use crate::{Image, Renderer};

/// Fewer layers than this are blended about as fast as the kept picture is copied.
const MIN_LAYERS: usize = 2;

/// The last picture of a comp's still bottom layers, for the frames of one unchanged project
/// (an export): see [`Renderer::backdrop`].
#[derive(Default)]
pub struct Backdrop(Mutex<Option<(u64, Arc<Image>)>>);

impl Backdrop {
    fn get(&self, key: u64) -> Option<Arc<Image>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).as_ref().filter(|(k, _)| *k == key).map(|(_, image)| image.clone())
    }

    fn keep(&self, key: u64, image: &Image) {
        let image = Arc::new(image.clone());
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((key, image));
    }
}

/// How many of a frame's bottom layers are still, and the key of their picture.
pub(crate) struct Still {
    pub layers: usize,
    key: u64,
}

impl<'a> Renderer<'a> {
    /// The still layers at the bottom of `visible`, `canvas` being where they are drawn. They
    /// are the ones that show the same at this frame and the one before.
    pub(crate) fn still_layers(&self, ctx: &EvalCtx<'a>, visible: &[&'a Layer], canvas: &Image) -> Option<Still> {
        // Only the frame itself: not a part of it, nor a comp drawn into another one.
        let whole = self.top && self.depth == 0 && self.outer.is_none() && self.opts.roi.is_none();
        if self.backdrop.is_none() || !whole || self.reads.is_some() || visible.len() <= MIN_LAYERS {
            return None;
        }
        let before = ctx.at(ctx.time - ctx.comp.frame_rate.frame_duration());
        let blurred = self.opts.motion_blur && self.comp_motion_blur(ctx);
        let (mut now, mut then) = (Walk::new(self), Walk::new(self));
        let mut key = KeyHasher(0xcbf2_9ce4_8422_2325);
        (ctx.comp_id, canvas.width, canvas.height).hash(&mut key);
        let mut still = Still { layers: 0, key: 0 };
        // The top layer moves, or the whole frame is still and is not drawn again at all.
        for layer in &visible[..visible.len() - 1] {
            // These show more than their own values and those of the layers they name.
            let alone = !layer.is_3d()
                && !layer.switches.collapse
                && !reads_comp_scene(layer)
                && !(blurred && (layer.switches.motion_blur || mask_motion_blur(layer, true)));
            if !alone {
                break;
            }
            let (Some(a), Some(b)) = (now.alone(ctx, layer, blurred), then.alone(&before, layer, blurred)) else { break };
            if a != b {
                break;
            }
            a.hash(&mut key);
            still = Still { layers: still.layers + 1, key: key.finish() };
        }
        (still.layers >= MIN_LAYERS).then_some(still)
    }

    /// Put the kept picture of `still` in `canvas`, if it is there.
    pub(crate) fn start_from(&self, still: &Still, canvas: &mut Image) -> bool {
        let Some(kept) = self.backdrop.and_then(|b| b.get(still.key)) else { return false };
        canvas.data.copy_from_slice(&kept.data);
        true
    }

    /// Keep `canvas`, which holds just the layers of `still`.
    pub(crate) fn keep_still(&self, still: &Still, canvas: &Image) {
        if let Some(b) = self.backdrop {
            b.keep(still.key, canvas);
        }
    }
}
