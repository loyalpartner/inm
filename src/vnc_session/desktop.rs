//! Decode complete RFB updates into a single bounded BGRA surface.
use super::{layout, skip_text};
use crate::session::Screen;
use gpui::RenderImage;
use std::io::{Error, Result};
use tokio::io::{AsyncRead, AsyncReadExt};

const MAX_PIXELS: usize = 4096 * 4096;
pub(super) const RAW: i32 = 0;
pub(super) const COPY_RECT: i32 = 1;
pub(super) const DESKTOP_SIZE: i32 = -223;
pub(super) const EXTENDED_DESKTOP_SIZE: i32 = -308;

#[derive(Debug, PartialEq)]
pub(super) enum Update {
    Pixels,
    Resize,
    ExtendedResize,
    Layout,
    Empty,
    Other,
}

pub(super) struct Desktop {
    width: u16,
    height: u16,
    pixels: image::RgbaImage,
    screens: Option<[Screen; 2]>,
    apple: bool,
    layout_probes_remaining: u8,
}
impl Desktop {
    pub(super) fn new(width: u16, height: u16) -> Result<Self> {
        if width == 0
            || height == 0
            || width > 8192
            || height > 8192
            || usize::from(width) * usize::from(height) > MAX_PIXELS
        {
            return Err(Error::other("桌面尺寸无效或过大"));
        }
        Ok(Self {
            width,
            height,
            screens: None,
            apple: false,
            layout_probes_remaining: 0,
            pixels: image::RgbaImage::from_pixel(
                width.into(),
                height.into(),
                image::Rgba([0, 0, 0, 255]),
            ),
        })
    }
    pub(super) fn with_apple_layout(mut self, apple: bool) -> Self {
        self.apple = apple;
        // The initial desktop can arrive in several updates. Stop probing
        // after startup so opening an app cannot change the chosen view.
        self.layout_probes_remaining = if apple { 8 } else { 0 };
        self
    }

    pub(super) fn screens(&mut self) -> Option<[Screen; 2]> {
        if self.screens.is_none() && self.layout_probes_remaining > 0 {
            self.layout_probes_remaining -= 1;
            self.screens = layout::apple_screens(&self.pixels);
        }
        self.screens
    }

    pub(super) fn snapshot(&self) -> RenderImage {
        RenderImage::new(smallvec::smallvec![image::Frame::new(self.pixels.clone())])
    }
    pub(super) fn request(&self, incremental: bool) -> [u8; 10] {
        let [a, b] = self.width.to_be_bytes();
        let [c, d] = self.height.to_be_bytes();
        [3, incremental as u8, 0, 0, 0, 0, a, b, c, d]
    }
    fn bounds(&self, x: u16, y: u16, w: u16, h: u16) -> Result<usize> {
        if w == 0
            || h == 0
            || w > self.width
            || h > self.height
            || x > self.width - w
            || y > self.height - h
        {
            return Err(Error::other("画面更新区域越界"));
        }
        Ok((usize::from(y) * usize::from(self.width) + usize::from(x)) * 4)
    }

    pub(super) async fn message(
        &mut self,
        kind: u8,
        r: &mut (impl AsyncRead + Unpin),
    ) -> Result<Update> {
        match kind {
            0 => {}
            2 => return Ok(Update::Other), // Bell
            3 => {
                r.read_exact(&mut [0; 3]).await?;
                skip_text(r).await?;
                return Ok(Update::Other);
            }
            _ => return Err(Error::other("不支持的 VNC 消息类型")),
        }
        r.read_u8().await?;
        let count = r.read_u16().await?;
        // Bound work per message, including overlapping CopyRects.
        let mut remaining = 4 * MAX_PIXELS;
        for index in 0..count {
            let x = r.read_u16().await?;
            let y = r.read_u16().await?;
            let w = r.read_u16().await?;
            let h = r.read_u16().await?;
            let encoding = r.read_i32().await?;
            if encoding == DESKTOP_SIZE && index + 1 == count {
                *self = Self::new(w, h)?.with_apple_layout(self.apple);
                return Ok(Update::Resize);
            }
            if encoding == EXTENDED_DESKTOP_SIZE && count == 1 {
                let screens = layout::read_screens(r, w, h).await?;
                // x and y are the reason and status, not pixel offsets.
                if x == 1 && y != 0 {
                    return Ok(Update::Other);
                }
                let resized = (w, h) != (self.width, self.height);
                if resized {
                    *self = Self::new(w, h)?.with_apple_layout(self.apple);
                }
                self.layout_probes_remaining = 0;
                self.screens = screens;
                return Ok(if resized {
                    Update::ExtendedResize
                } else {
                    Update::Layout
                });
            }
            let dest = self.bounds(x, y, w, h)?;
            remaining = remaining
                .checked_sub(usize::from(w) * usize::from(h))
                .ok_or_else(|| Error::other("单次画面更新过大"))?;
            let stride = usize::from(self.width) * 4;
            let len = usize::from(w) * 4;
            let rows = usize::from(h);
            match encoding {
                RAW => {
                    for row in 0..rows {
                        let start = dest + row * stride;
                        let line =
                            &mut self.pixels.as_flat_samples_mut().samples[start..start + len];
                        r.read_exact(line).await?;
                        for pixel in line.as_chunks_mut::<4>().0 {
                            pixel[3] = 255;
                        }
                    }
                }
                COPY_RECT => {
                    let src = self.bounds(r.read_u16().await?, r.read_u16().await?, w, h)?;
                    // Copy overlapping rows in memmove order.
                    for i in 0..rows {
                        let offset = if src < dest { rows - 1 - i } else { i } * stride;
                        self.pixels
                            .as_flat_samples_mut()
                            .samples
                            .copy_within(src + offset..src + offset + len, dest + offset);
                    }
                }
                _ => return Err(Error::other("不支持的 VNC 画面编码")),
            }
        }
        Ok(if count > 0 {
            Update::Pixels
        } else {
            Update::Empty
        })
    }
}
