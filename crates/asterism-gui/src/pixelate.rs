//! Turning a cover into pixel art.

use adw::gtk::{graphene, gsk};
use adw::prelude::*;
use adw::{gdk, glib, gtk};

/// The size of one pixel, the same as in the icons and the corners.
const PIXEL: i32 = 2;

/// Make an image so small that each of its pixels becomes one large pixel in a
/// frame of this size. What doesn't fit the shape of the frame is cut off.
pub fn shrink(texture: &gdk::Texture, (width, height): (i32, i32)) -> gdk::Texture {
    let mut downloader = gdk::TextureDownloader::new(texture);
    // Premultiplied: see-through pixels have no color that could mix in.
    let format = gdk::MemoryFormat::R8g8b8a8Premultiplied;
    downloader.set_format(format);
    let (bytes, stride) = downloader.download_bytes();
    let from = (texture.width() as usize, texture.height() as usize);
    let columns = (width / PIXEL).max(1);
    let rows = (height / PIXEL).max(1);
    let small = average(&bytes, stride, from, (columns as usize, rows as usize));
    let small = glib::Bytes::from_owned(small);
    gdk::MemoryTexture::new(columns, rows, format, &small, columns as usize * 4).upcast()
}

/// Enlarge a small image again, with sharp edges between its pixels.
pub fn enlarge(small: &gdk::Texture) -> Option<gdk::Paintable> {
    let width = (small.width() * PIXEL) as f32;
    let height = (small.height() * PIXEL) as f32;
    let snapshot = gtk::Snapshot::new();
    let area = graphene::Rect::new(0.0, 0.0, width, height);
    snapshot.append_scaled_texture(small, gsk::ScalingFilter::Nearest, &area);
    snapshot.to_paintable(Some(&graphene::Size::new(width, height)))
}

/// Each new pixel is the average of the old ones in its place. There are four
/// bytes per pixel, and `stride` bytes per line.
fn average(
    bytes: &[u8],
    stride: usize,
    (width, height): (usize, usize),
    (columns, rows): (usize, usize),
) -> Vec<u8> {
    // The largest part in the middle that has the new shape.
    let (used_width, used_height) = if width * rows > height * columns {
        ((height * columns / rows).max(1), height)
    } else {
        (width, (width * rows / columns).max(1))
    };
    let left = (width - used_width) / 2;
    let top = (height - used_height) / 2;
    // The old pixels for one new one; never none, even in a tiny image.
    let part = |i: usize, count: usize, used: usize, start: usize| {
        let from = i * used / count;
        let to = ((i + 1) * used / count).max(from + 1);
        start + from..start + to
    };
    let mut out = Vec::with_capacity(columns * rows * 4);
    for row in 0..rows {
        let ys = part(row, rows, used_height, top);
        for column in 0..columns {
            let xs = part(column, columns, used_width, left);
            let mut sums = [0; 4];
            for y in ys.clone() {
                for x in xs.clone() {
                    let start = y * stride + x * 4;
                    for (sum, byte) in sums.iter_mut().zip(&bytes[start..start + 4]) {
                        *sum += usize::from(*byte);
                    }
                }
            }
            let count = xs.len() * ys.len();
            out.extend(sums.map(|sum| (sum / count) as u8));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gray pixels, with two unused bytes at the end of each line.
    fn image(lines: &[&[u8]]) -> (Vec<u8>, usize) {
        let mut bytes = Vec::new();
        for line in lines {
            bytes.extend(line.iter().flat_map(|gray| [*gray; 4]));
            bytes.extend([99; 2]);
        }
        (bytes, lines[0].len() * 4 + 2)
    }

    #[test]
    fn averages_and_cuts_off_the_sides() {
        let (bytes, stride) = image(&[&[200, 10, 20, 200], &[200, 30, 40, 200]]);
        assert_eq!(average(&bytes, stride, (4, 2), (1, 1)), [25; 4]);
        let (bytes, stride) = image(&[&[200], &[7], &[200]]);
        assert_eq!(average(&bytes, stride, (1, 3), (1, 1)), [7; 4]);
    }

    #[test]
    fn small_images_of_any_shape_work() {
        for (width, height) in [(1, 1), (1, 50), (50, 1), (7, 5), (79, 121)] {
            let bytes = vec![5; width * height * 4];
            let small = average(&bytes, width * 4, (width, height), (80, 120));
            assert_eq!(small, vec![5; 80 * 120 * 4]);
        }
    }
}
