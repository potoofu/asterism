//! The icon inside of a Windows program, as a PNG image.
//!
//! A program has a tree of resources: first by type, then by number, then by
//! language. Type 14 lists the sizes of an icon, and type 3 has the images.
//! Files are not trusted: every access is checked, and anything unexpected
//! means that there is no icon.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

const IMAGE: u32 = 3;
const GROUP: u32 = 14;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
/// More than any real program has.
const MAX_RESOURCES: u32 = 256 * 1024 * 1024;
/// Smaller ones are no better than none.
const MIN_SIZE: u32 = 32;
const MAX_SIZE: u32 = 1024;

pub fn read(exe: &Path) -> Option<Vec<u8>> {
    // Anything else, such as a pipe, could block forever.
    if !exe.metadata().ok()?.is_file() {
        return None;
    }
    best(&Resources::read(&File::open(exe).ok()?)?)
}

fn best(resources: &Resources) -> Option<Vec<u8>> {
    // Windows shows the first icon, too.
    let group = resources.find(GROUP, None)?;
    let count = u16_at(group, 4)? as usize;
    let mut images = Vec::new();
    for entry in group.get(6..)?.as_chunks::<14>().0.iter().take(count) {
        // 0 stands for 256.
        let width = if entry[0] == 0 { 256 } else { entry[0] as u32 };
        images.push((width, u16_at(entry, 6)?, u16_at(entry, 12)?));
    }
    // The largest, and then the one with the most colors.
    images.sort_by(|a, b| b.cmp(a));
    images.iter().find_map(|(_, _, number)| {
        let image = resources.find(IMAGE, Some(*number as u32))?;
        match image.starts_with(PNG) {
            true => checked_png(image),
            false => convert(image),
        }
    })
}

struct Resources {
    data: Vec<u8>,
    /// Where `data` is once Windows has loaded the program.
    address: u32,
}

impl Resources {
    fn read(file: &File) -> Option<Self> {
        let part = |start: u64, length: usize| {
            let mut data = vec![0; length];
            file.read_exact_at(&mut data, start).ok()?;
            Some(data)
        };
        let dos = part(0, 64)?;
        if !dos.starts_with(b"MZ") {
            return None;
        }
        let header = u32_at(&dos, 60)? as u64;
        let main = part(header, 24)?;
        if !main.starts_with(b"PE\0\0") {
            return None;
        }
        let (sections, optional) = (u16_at(&main, 6)?, u16_at(&main, 20)?);
        let settings = part(header + 24, optional as usize)?;
        // 32 and 64 bit programs differ in what comes before the list.
        let list = match u16_at(&settings, 0)? {
            0x10b => 96,
            0x20b => 112,
            _ => return None,
        };
        let address = u32_at(&settings, list + 2 * 8)?;
        let table = part(header + 24 + optional as u64, sections as usize * 40)?;
        for section in table.as_chunks::<40>().0 {
            let (start, size) = (u32_at(section, 12)?, u32_at(section, 16)?);
            let offset = address.checked_sub(start).filter(|o| *o < size);
            let Some(offset) = offset.filter(|_| address != 0) else {
                continue;
            };
            let length = size - offset;
            let place = u32_at(section, 20)? as u64 + offset as u64;
            let there = file.metadata().ok()?.len();
            if length > MAX_RESOURCES || place + length as u64 > there {
                return None;
            }
            return Some(Self {
                data: part(place, length as usize)?,
                address,
            });
        }
        None
    }

    /// The first resource of a type, or the one with a number.
    fn find(&self, kind: u32, number: Option<u32>) -> Option<&[u8]> {
        let numbers = self.enter(0, Some(kind))?;
        let languages = self.enter(numbers, number)?;
        let entry = self.enter(languages, None)? as usize;
        let start = u32_at(&self.data, entry)?.checked_sub(self.address)? as usize;
        let size = u32_at(&self.data, entry + 4)? as usize;
        self.data.get(start..start.checked_add(size)?)
    }

    /// Where an entry of a folder leads. Without a number, the first entry.
    fn enter(&self, folder: u32, number: Option<u32>) -> Option<u32> {
        let folder = folder as usize;
        let named = u16_at(&self.data, folder + 12)? as usize;
        let numbered = u16_at(&self.data, folder + 14)? as usize;
        for i in 0..named + numbered {
            let entry = folder + 16 + i * 8;
            let id = u32_at(&self.data, entry)?;
            if number.is_none_or(|n| n == id) {
                // The highest bit marks another folder.
                return Some(u32_at(&self.data, entry + 4)? & 0x7fff_ffff);
            }
        }
        None
    }
}

pub(crate) fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

pub(crate) fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// Whoever shows the image later may not expect a huge one.
fn checked_png(image: &[u8]) -> Option<Vec<u8>> {
    let side = |at| Some(u32::from_be_bytes(image.get(at..at + 4)?.try_into().ok()?));
    let (width, height) = (side(16)?, side(20)?);
    let fine = MIN_SIZE..=MAX_SIZE;
    (fine.contains(&width) && fine.contains(&height)).then(|| image.to_vec())
}

/// Older images are like a BMP file, from the bottom to the top, followed by
/// a mask with one bit per pixel that tells what is see-through.
fn convert(image: &[u8]) -> Option<Vec<u8>> {
    let header = u32_at(image, 0)? as usize;
    // The height counts the image and the mask.
    let (width, height) = (u32_at(image, 4)?, u32_at(image, 8)? / 2);
    let fine = MIN_SIZE..=MAX_SIZE;
    let compressed = u32_at(image, 16)? != 0;
    if header < 40 || compressed || !fine.contains(&width) || !fine.contains(&height) {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    let bits = u16_at(image, 14)? as usize;
    let colors = match (bits, u32_at(image, 32)? as usize) {
        (1 | 4 | 8, 0) => 1 << bits,
        (1 | 4 | 8, n) if n <= 1 << bits => n,
        (24 | 32, _) => 0,
        _ => return None,
    };
    let palette = image.get(header..header.checked_add(colors * 4)?)?;
    // Each line fills whole groups of four bytes.
    let line = |bits: usize| (w * bits).div_ceil(32) * 4;
    let pixels = image.get(header + colors * 4..)?;
    let mask = pixels.get(line(bits) * h..)?;

    let mut out = Vec::with_capacity(w * h * 4);
    for y in (0..h).rev() {
        let row = pixels.get(y * line(bits)..)?;
        for x in 0..w {
            let color = if bits >= 24 {
                row.get(x * bits / 8..)?
            } else {
                let byte = *row.get(x * bits / 8)? as usize;
                let index = byte >> (8 - bits - x * bits % 8) & ((1 << bits) - 1);
                palette.get(index * 4..)?
            };
            // Stored as blue, green, red.
            out.extend([*color.get(2)?, *color.get(1)?, *color.first()?]);
            out.push(if bits == 32 { *color.get(3)? } else { 255 });
        }
    }
    // Some have 32 bits but leave the last 8 empty, and only use the mask.
    let has_alpha = bits == 32 && out.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    if !has_alpha {
        for (i, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i % w, h - 1 - i / w);
            let byte = mask.get(y * line(1) + x / 8).copied().unwrap_or(0);
            let hidden = byte >> (7 - x % 8) & 1 == 1;
            pixel[3] = if hidden { 0 } else { 255 };
        }
    }
    encode(width, height, &out)
}

fn encode(width: u32, height: u32, pixels: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(pixels).ok()?;
    writer.finish().ok()?;
    Some(out)
}

/// A small program with one icon, for tests.
#[cfg(test)]
pub(crate) fn sample(image: &[u8]) -> Vec<u8> {
    const ADDRESS: u32 = 0x1000;
    let mut tree = Vec::new();
    let folder = |tree: &mut Vec<u8>, entries: &[(u32, u32)]| {
        tree.extend([0; 14]);
        tree.extend((entries.len() as u16).to_le_bytes());
        for (id, to) in entries {
            tree.extend(id.to_le_bytes());
            tree.extend(to.to_le_bytes());
        }
    };
    const SUB: u32 = 1 << 31;
    folder(&mut tree, &[(IMAGE, SUB | 32), (GROUP, SUB | 56)]);
    folder(&mut tree, &[(7, SUB | 80)]);
    folder(&mut tree, &[(1, SUB | 104)]);
    folder(&mut tree, &[(1033, 128)]);
    folder(&mut tree, &[(1033, 144)]);
    for (start, size) in [(180, image.len() as u32), (160, 20)] {
        tree.extend((ADDRESS + start).to_le_bytes());
        tree.extend(size.to_le_bytes());
        tree.extend([0; 8]);
    }
    tree.extend([0, 0, 1, 0, 1, 0]);
    tree.extend([32, 32, 0, 0, 1, 0, 24, 0, 0, 0, 0, 0, 7, 0]);
    tree.extend(image);

    let mut exe = vec![0; 64 + 24 + 224 + 40];
    exe[..2].copy_from_slice(b"MZ");
    exe[60] = 64;
    exe[64..68].copy_from_slice(b"PE\0\0");
    exe[70] = 1;
    exe[84] = 224;
    exe[88..90].copy_from_slice(&0x10bu16.to_le_bytes());
    exe[88 + 112..88 + 116].copy_from_slice(&ADDRESS.to_le_bytes());
    let section = 88 + 224;
    let place = exe.len() as u32;
    for (at, number) in [(12, ADDRESS), (16, tree.len() as u32), (20, place)] {
        exe[section + at..section + at + 4].copy_from_slice(&number.to_le_bytes());
    }
    exe.extend(tree);
    exe
}

/// 32x32 pixels with 24 bits: all red, and the top left one see-through.
#[cfg(test)]
pub(crate) fn sample_image() -> Vec<u8> {
    let mut image = Vec::new();
    for number in [40u32, 32, 64, 1 | 24 << 16, 0, 0, 0, 0, 0, 0] {
        image.extend(number.to_le_bytes());
    }
    image.extend([0, 0, 255].repeat(32 * 32));
    let mut mask = [0; 4 * 32];
    mask[4 * 31] = 0x80;
    image.extend(mask);
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.exe");
        std::fs::write(&file, bytes).unwrap();
        read(&file)
    }

    #[test]
    fn converts_old_images() {
        let icon = read_bytes(&sample(&sample_image())).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(icon));
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; 32 * 32 * 4];
        reader.next_frame(&mut pixels).unwrap();
        assert_eq!(pixels[..8], [255, 0, 0, 0, 255, 0, 0, 255]);
        assert!(
            pixels[4..]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [255, 0, 0, 255])
        );
    }

    #[test]
    fn takes_png_images_as_they_are() {
        let image = encode(32, 32, &[9; 32 * 32 * 4]).unwrap();
        assert_eq!(read_bytes(&sample(&image)), Some(image));
        let huge = [PNG, &[0; 8], &[0, 0, 0xff, 0xff], &[0, 0, 0xff, 0xff]].concat();
        assert_eq!(read_bytes(&sample(&huge)), None);
    }

    #[test]
    fn damaged_files_have_no_icon() {
        let whole = sample(&sample_image());
        for length in 0..whole.len() {
            assert_eq!(read_bytes(&whole[..length]), None);
        }
        // Must not panic or hang, whatever comes out.
        for at in 0..700 {
            for new in [0, 1, 0x7f, 0xff] {
                let mut bytes = whole.clone();
                bytes[at] = new;
                read_bytes(&bytes);
            }
        }
    }

    /// The programs that come with Wine: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn reads_wines_programs() {
        for name in ["explorer", "winecfg", "notepad", "regedit"] {
            let icon = read(Path::new(&format!(
                "/usr/lib/wine/x86_64-windows/{name}.exe"
            )));
            println!("{name}: {:?}", icon.map(|i| i.len()));
        }
    }
}
