//! What a comp's layers are drawn on.

use std::sync::Arc;

use effectcraft_effects::Buf;
use effectcraft_raster::warp::{Warp, draw_warps, pack_warps};
use effectcraft_raster::{Image, Pack};

/// A layer's pixels, kept until they are drawn.
pub(crate) struct Source(pub Arc<Buf>);

impl AsRef<Image> for Source {
    fn as_ref(&self) -> &Image {
        &self.0.img
    }
}

/// An image that layers are drawn on, from the bottom up. Those that only have to be placed wait
/// until something needs the pixels, and are then all drawn together: see [`draw_warps`].
pub(crate) struct Canvas {
    pub width: u32,
    pub height: u32,
    /// (empty while nothing is drawn)
    img: Image,
    waiting: Vec<Warp<Source>>,
    /// Bytes of the layers that wait.
    bytes: usize,
}

/// Bytes of layers that may wait, in canvases: they would otherwise be freed one by one.
const WAITING: usize = 3;

impl Canvas {
    /// A clear one.
    pub fn new(width: u32, height: u32) -> Canvas {
        Canvas { width, height, img: Image::new(0, 0), waiting: Vec::new(), bytes: 0 }
    }

    pub fn of(img: Image) -> Canvas {
        Canvas { width: img.width, height: img.height, img, waiting: Vec::new(), bytes: 0 }
    }

    /// Draw a layer on top, now or later.
    pub fn draw(&mut self, warp: Warp<Source>) {
        self.bytes = self.bytes.saturating_add(warp.bytes());
        self.waiting.push(warp);
        let canvas = (self.width as usize).saturating_mul(self.height as usize).saturating_mul(size_of::<effectcraft_raster::Px>());
        if self.bytes > canvas.saturating_mul(WAITING) {
            self.image();
        }
    }

    /// The image with all that was drawn so far.
    pub fn image(&mut self) -> &mut Image {
        if (self.img.width, self.img.height) != (self.width, self.height) {
            self.img = Image::new(self.width, self.height);
        }
        draw_warps(&mut self.img, &self.waiting);
        self.waiting.clear();
        self.bytes = 0;
        &mut self.img
    }

    /// The bytes of [`Canvas::finish`]. The image need not exist for them.
    pub fn pack(self, to: Pack) -> Vec<u8> {
        let below = ((self.img.width, self.img.height) == (self.width, self.height)).then_some(&self.img);
        pack_warps((self.width, self.height), below, &self.waiting, to)
    }

    pub fn finish(mut self) -> Image {
        self.image();
        self.img
    }
}
