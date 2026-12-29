//! Apply every ordered damage rectangle. Only snapshot a changed surface
//! when the visible tab has room for another GPUI texture.
use super::Desktop;
use gpui::RenderImage;
use ironrdp_client::rdp::DesktopUpdate;
use smallvec::smallvec;

#[derive(Default)]
pub(super) struct Surface {
    size: Desktop,
    bgra: Vec<u8>,
    pub dirty: bool,
}

impl Surface {
    pub fn update(&mut self, update: DesktopUpdate) -> Result<(), &'static str> {
        // DesktopUpdate::new validates the inclusive rectangle and pixel count.
        let (pixels, width, height, rect) = update.into_parts();
        let size = (width.get(), height.get());
        let stride = usize::from(size.0);
        let count = stride * usize::from(size.1);
        if size != self.size {
            if count > 4096 * 4096 || pixels.len() != count {
                return Err("远程画面过大或缺少完整首帧");
            }
            self.bgra = vec![0; count * 4];
            self.size = size;
        }
        let columns = usize::from(rect.right - rect.left) + 1;
        let start = usize::from(rect.top) * stride + usize::from(rect.left);
        for (y, row) in pixels.chunks_exact(columns).enumerate() {
            let offset = (start + y * stride) * 4;
            let target = &mut self.bgra[offset..offset + columns * 4];
            for (dest, pixel) in target.as_chunks_mut::<4>().0.iter_mut().zip(row) {
                *dest = (pixel | 0xff000000).to_le_bytes();
            }
        }
        self.dirty = true;
        Ok(())
    }

    pub fn snapshot(&mut self) -> Option<RenderImage> {
        if !std::mem::take(&mut self.dirty) {
            return None;
        }
        let image =
            image::RgbaImage::from_raw(self.size.0.into(), self.size.1.into(), self.bgra.clone())?;
        Some(RenderImage::new(smallvec![image::Frame::new(image)]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_pdu::geometry::InclusiveRectangle;
    fn patch(
        (w, h): Desktop,
        [left, top, right, bottom]: [u16; 4],
        pixels: Vec<u32>,
    ) -> DesktopUpdate {
        DesktopUpdate::new(
            pixels,
            w.try_into().unwrap(),
            h.try_into().unwrap(),
            InclusiveRectangle {
                left,
                top,
                right,
                bottom,
            },
        )
        .unwrap()
    }

    #[test]
    fn damage_updates_compose_in_order_and_snapshots_are_immutable() {
        let mut surface = Surface::default();
        surface
            .update(patch((3, 2), [0, 0, 2, 1], vec![0x123456; 6]))
            .unwrap();
        let before = surface.snapshot().unwrap();
        assert!(surface.snapshot().is_none());
        surface
            .update(patch((3, 2), [1, 0, 2, 1], vec![1, 2, 3, 4]))
            .unwrap();
        surface
            .update(patch((3, 2), [2, 1, 2, 1], vec![5]))
            .unwrap();
        let after = surface.snapshot().unwrap();
        assert_eq!(
            before.as_bytes(0).unwrap(),
            [0x56, 0x34, 0x12, 255].repeat(6)
        );
        assert_eq!(
            after.as_bytes(0).unwrap(),
            &[
                0x56, 0x34, 0x12, 255, 1, 0, 0, 255, 2, 0, 0, 255, 0x56, 0x34, 0x12, 255, 3, 0, 0,
                255, 5, 0, 0, 255
            ]
        );
    }

    #[test]
    fn new_dimensions_require_a_fresh_complete_frame() {
        let mut surface = Surface::default();
        surface
            .update(patch((2, 1), [0, 0, 1, 0], vec![1, 2]))
            .unwrap();
        assert!(
            surface
                .update(patch((1, 2), [0, 0, 0, 0], vec![3]))
                .is_err()
        );
        assert!(
            surface
                .update(patch((65535, 65535), [0, 0, 0, 0], vec![4]))
                .is_err()
        );
        surface
            .update(patch((1, 2), [0, 0, 0, 1], vec![5, 6]))
            .unwrap();
        assert_eq!(
            surface.snapshot().unwrap().as_bytes(0).unwrap(),
            &[5, 0, 0, 255, 6, 0, 0, 255]
        );
    }
}
