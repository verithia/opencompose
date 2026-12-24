//! Reuse pixels only when the recording view confirms an integral, rigid pan.
//! The arrangement remains the sole painter, including the transport and cursor.
use super::super::VideoSpec;

#[derive(Clone, Copy, serde::Deserialize)]
pub(super) struct Surface {
    width: usize,
    height: usize,
    left: usize,
    top: usize,
    bottom: usize,
    scroll: usize,
    cursor: usize,
    revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

pub(super) struct Changes {
    surface: Surface,
    shift: usize,
    pub patches: Vec<Rect>,
}

impl Surface {
    pub fn fits(self, spec: VideoSpec) -> bool {
        self.width == spec.width as usize
            && self.height == spec.height as usize
            && self.left < self.width
            && self.top > 0
            && self.top < self.bottom
            && self.bottom <= self.height
            && (self.left..=self.width).contains(&self.cursor)
    }

    pub fn changes(self, next: Self) -> Option<Changes> {
        let shift = next.scroll.checked_sub(self.scroll)?;
        if self.width != next.width
            || self.height != next.height
            || self.left != next.left
            || self.top != next.top
            || self.bottom != next.bottom
            || self.revision != next.revision
            || shift >= self.width - self.left
        {
            return None;
        }
        // Cover both the playhead's previous (now shifted) shadow and its new
        // position. Include a margin inside the incoming edge for antialiasing.
        const MARGIN: usize = 12;
        let old = self.cursor.saturating_sub(shift);
        let start = old.min(next.cursor).saturating_sub(MARGIN) & !1;
        let end = (old.max(next.cursor) + MARGIN)
            .next_multiple_of(2)
            .min(self.width);
        let edge = self.width.saturating_sub(shift + MARGIN) & !1;
        // Retina WebKit rounds fractional point sizes before returning an
        // NSImage. Pad the capture outwards only, never pan a footer pixel.
        let y = self.top & !1;
        let bottom = self.bottom.next_multiple_of(2).min(self.height);
        let strip = |x, right| Rect {
            x,
            y,
            width: right - x,
            height: bottom - y,
        };
        let mut patches = vec![Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.top.next_multiple_of(2),
        }];
        if shift == 0 {
            patches.push(strip(start, end));
        } else if end >= edge {
            patches.push(strip(start.min(edge), self.width));
        } else {
            patches.push(strip(start, end));
            patches.push(strip(edge, self.width));
        }
        Some(Changes {
            surface: self,
            shift,
            patches,
        })
    }
}

impl Changes {
    pub fn pan(&self, frame: &mut [u8]) {
        if self.shift == 0 {
            return;
        }
        let s = self.surface;
        let stride = s.width * 4;
        for row in frame[s.top * stride..s.bottom * stride].chunks_exact_mut(stride) {
            row.copy_within((s.left + self.shift) * 4.., s.left * 4);
        }
    }

    pub fn overlay(&self, frame: &mut [u8], rect: Rect, bytes: &[u8]) -> Result<(), String> {
        let stride = self.surface.width * 4;
        let row_bytes = rect.width * 4;
        if bytes.len() != row_bytes * rect.height {
            return Err("The timeline returned an invalid video region.".into());
        }
        for (row, source) in bytes.chunks_exact(row_bytes).enumerate() {
            let offset = (row + rect.y) * stride + rect.x * 4;
            frame[offset..offset + row_bytes].copy_from_slice(source);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Surface = Surface {
        width: 128,
        height: 80,
        left: 20,
        top: 12,
        bottom: 73,
        scroll: 0,
        cursor: 20,
        revision: 1,
    };

    #[test]
    fn changed_layout_new_assets_and_discontinuous_scroll_need_a_fresh_frame() {
        let spec = VideoSpec {
            width: 128,
            height: 80,
            fps: 30,
        };
        assert!(BASE.fits(spec));
        assert!(!Surface { height: 81, ..BASE }.fits(spec));
        assert!(
            !Surface {
                cursor: 130,
                ..BASE
            }
            .fits(spec)
        );
        assert!(
            !Surface {
                top: BASE.bottom,
                ..BASE
            }
            .fits(spec)
        );
        for changed in [
            Surface {
                revision: 2,
                ..BASE
            },
            Surface { left: 21, ..BASE },
            Surface { top: 13, ..BASE },
            Surface { bottom: 70, ..BASE },
            Surface {
                scroll: 108,
                ..BASE
            },
        ] {
            assert!(BASE.changes(changed).is_none());
            assert!(changed.changes(BASE).is_none());
        }
    }

    #[test]
    fn pan_reuses_exact_pixels_without_moving_headers_footer_or_stale_cursor() {
        let source = |s: Surface, x: usize, y: usize| {
            if y < s.top {
                return s.cursor as u8;
            }
            if y >= s.bottom {
                return 233;
            }
            if x.abs_diff(s.cursor) <= 6 {
                return 254;
            }
            if x < s.left {
                return 253;
            }
            (x + s.scroll + y) as u8
        };
        let read = |s: Surface, rect: Rect| {
            (rect.y..rect.y + rect.height)
                .flat_map(|y| (rect.x..rect.x + rect.width).flat_map(move |x| [source(s, x, y); 4]))
                .collect::<Vec<_>>()
        };
        let full = Rect {
            x: 0,
            y: 0,
            width: BASE.width,
            height: BASE.height,
        };
        let mut frame = read(BASE, full);
        let mut prev = BASE;
        for (cursor, scroll) in [(23, 0), (91, 0), (91, 2), (90, 3), (117, 19), (128, 19)] {
            let next = Surface {
                cursor,
                scroll,
                ..BASE
            };
            let changes = prev.changes(next).unwrap();
            changes.pan(&mut frame);
            for &rect in &changes.patches {
                assert_eq!((rect.width % 2, rect.height % 2), (0, 0));
                assert!(changes.overlay(&mut frame, rect, &[0]).is_err());
                changes
                    .overlay(&mut frame, rect, &read(next, rect))
                    .unwrap();
            }
            assert_eq!(frame, read(next, full));
            prev = next;
        }
    }
}
