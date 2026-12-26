//! The image on the system clipboard. Read here because webviews differ in
//! whether and how they hand images to a page. Only on a paste by the person.

use arboard::{Clipboard, Error};

/// The clipboard's image as PNG; `None` if there is none.
pub fn image_png() -> Result<Option<Vec<u8>>, String> {
    let mut clipboard = Clipboard::new().map_err(|e| format!("reading the clipboard: {e}"))?;
    // A copied file may come with its icon as the image: not what was meant.
    if clipboard.get().file_list().is_ok_and(|f| !f.is_empty()) {
        return Err("copied files cannot be pasted yet; drop them on the window instead".into());
    }
    match clipboard.get_image() {
        Ok(i) => encode(i.width, i.height, &i.bytes).map(Some),
        Err(Error::ContentNotAvailable) => Ok(None),
        Err(e) => Err(format!("reading the clipboard: {e}")),
    }
}

fn encode(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let size = |n: usize| u32::try_from(n).map_err(|_| "the image is too large".to_string());
    let mut out = vec![];
    let mut png = png::Encoder::new(&mut out, size(width)?, size(height)?);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header()
        .and_then(|mut w| w.write_image_data(rgba))
        .map_err(|e| format!("encoding the image: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_png() {
        let rgba = [255, 0, 0, 255, 0, 0, 255, 128];
        let png = encode(2, 1, &rgba).unwrap();
        let mut r = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(buf, rgba);
        assert!(encode(2, 2, &rgba).is_err());
    }
}
