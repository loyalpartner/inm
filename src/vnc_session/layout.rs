//! Screen geometry in RFB framebuffer coordinates.
use crate::session::Screen;
use std::io::Result;
use tokio::io::{AsyncRead, AsyncReadExt};

/// Consume the whole ExtendedDesktopSize payload even if the layout cannot
/// be shown as two independent views (mirroring, more than two screens...).
pub(super) async fn read_screens(
    reader: &mut (impl AsyncRead + Unpin),
    width: u16,
    height: u16,
) -> Result<Option<[Screen; 2]>> {
    let count = reader.read_u8().await?;
    reader.read_exact(&mut [0; 3]).await?;
    if count != 2 {
        reader
            .read_exact(&mut vec![0; usize::from(count) * 16])
            .await?;
        return Ok(None);
    }
    let mut pair = [Screen::new(0, 0, 0, 0); 2];
    for screen in &mut pair {
        reader.read_u32().await?; // id
        *screen = Screen::new(
            reader.read_u16().await?.into(),
            reader.read_u16().await?.into(),
            reader.read_u16().await?.into(),
            reader.read_u16().await?.into(),
        );
        reader.read_u32().await?; // flags
    }
    let [a, b] = pair;
    let valid = pair.iter().all(|s| {
        s.width > 0
            && s.height > 0
            && s.x + s.width <= width.into()
            && s.y + s.height <= height.into()
    });
    let separate = a.x + a.width <= b.x
        || b.x + b.width <= a.x
        || a.y + a.height <= b.y
        || b.y + b.height <= a.y;
    Ok((valid && separate).then_some(pair))
}

/// Apple Screen Sharing can send only a composite image. Look for a single
/// step from a full-width band to a narrower band with constant black padding.
/// Transposing the scan covers side-by-side monitors. Never bisect by aspect
/// ratio alone: ordinary ultrawide displays must remain intact.
pub(super) fn apple_screens(image: &image::RgbaImage) -> Option<[Screen; 2]> {
    detect_step(image, false).or_else(|| detect_step(image, true))
}

fn detect_step(image: &image::RgbaImage, transpose: bool) -> Option<[Screen; 2]> {
    let (w, h) = if transpose {
        (image.height(), image.width())
    } else {
        image.dimensions()
    };
    const MIN: u32 = 240;
    if h < 2 * MIN || w < MIN * 2 {
        return None;
    }
    let span = |row| {
        let lit = |&col: &u32| {
            let (x, y) = if transpose { (row, col) } else { (col, row) };
            image.get_pixel(x, y).0[..3] != [0; 3]
        };
        let left = (0..w).find(lit)?;
        let right = (left..w).rfind(lit)?;
        Some((left, right + 1))
    };
    let full = (0, w);
    let first = span(MIN / 2)?;
    let last = span(h - MIN / 2)?;
    let narrow = match (first == full, last == full) {
        (true, false) => last,
        (false, true) => first,
        _ => return None,
    };
    if !(MIN..=w - 64).contains(&(narrow.1 - narrow.0)) {
        return None;
    }

    // Search for the exact join, then check both bands at regular intervals.
    let (mut lo, mut hi) = (MIN / 2, h - MIN / 2);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if span(mid)? == first {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let band = |start, end, (left, right): (u32, u32)| {
        let length = end - start;
        let breadth = right - left;
        if length < MIN
            || length > 4 * breadth
            || breadth > 4 * length
            || (1..16).any(|i| span(start + length * i / 16) != Some((left, right)))
        {
            return None;
        }
        Some(if transpose {
            Screen::new(start, left, length, breadth)
        } else {
            Screen::new(left, start, breadth, length)
        })
    };
    if span(hi)? != last {
        return None;
    }
    let mut pair = [band(0, hi, first)?, band(hi, h, last)?];
    pair.sort_by_key(|s| std::cmp::Reverse(s.width * s.height));
    Some(pair)
}
