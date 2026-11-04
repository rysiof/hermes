//! What needs drawing again: a few rectangles, merged where one rectangle costs no more than two, as LVGL's
//! invalidation does, so that a change redraws only near itself and a screenful of small changes doesn't redraw
//! the same pixels many times.

use crate::geom::Rect;

pub struct DirtyAreas<const N: usize> {
    rects: [Rect; N],
    len: usize,
}

impl<const N: usize> Default for DirtyAreas<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> DirtyAreas<N> {
    pub const fn new() -> Self {
        Self {
            rects: [Rect::EMPTY; N],
            len: 0,
        }
    }

    pub fn as_slice(&self) -> &[Rect] {
        &self.rects[..self.len]
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// Adds what's of `rect` on the screen `bounds`.
    pub fn add(&mut self, rect: Rect, bounds: Rect) {
        let rect = rect.intersect(&bounds);
        if rect.is_empty() || self.as_slice().iter().any(|r| r.contains_rect(&rect)) {
            return;
        }
        // What this covers isn't needed any more.
        let mut kept = 0;
        for index in 0..self.len {
            if !rect.contains_rect(&self.rects[index]) {
                self.rects[kept] = self.rects[index];
                kept += 1;
            }
        }
        self.len = kept;
        if self.len == N {
            // Full: into whichever it makes the least bigger.
            let index = (0..N)
                .min_by_key(|&index| self.rects[index].union(&rect).area() - self.rects[index].area())
                .unwrap_or(0);
            self.rects[index] = self.rects[index].union(&rect);
        } else {
            self.rects[self.len] = rect;
            self.len += 1;
        }
        self.merge();
    }

    /// Joins any two whose union is no bigger than both of them, until no two are.
    fn merge(&mut self) {
        let mut changed = true;
        while changed {
            changed = false;
            'pairs: for i in 0..self.len {
                for j in i + 1..self.len {
                    let union = self.rects[i].union(&self.rects[j]);
                    if union.area() <= self.rects[i].area() + self.rects[j].area() {
                        self.rects[i] = union;
                        self.rects[j] = self.rects[self.len - 1];
                        self.len -= 1;
                        changed = true;
                        break 'pairs;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(0, 0, 320, 240);

    fn covered(areas: &DirtyAreas<4>, x: i32, y: i32) -> bool {
        areas
            .as_slice()
            .iter()
            .any(|r| r.contains(crate::geom::Point::new(x, y)))
    }

    #[test]
    fn far_apart_changes_stay_apart() {
        let mut areas = DirtyAreas::<4>::new();
        areas.add(Rect::new(0, 0, 10, 10), SCREEN);
        areas.add(Rect::new(200, 200, 10, 10), SCREEN);
        assert_eq!(areas.as_slice().len(), 2);
    }

    #[test]
    fn neighbours_and_overlaps_are_joined() {
        let mut areas = DirtyAreas::<4>::new();
        areas.add(Rect::new(0, 0, 10, 10), SCREEN);
        // Side by side: one rectangle is exactly both.
        areas.add(Rect::new(10, 0, 10, 10), SCREEN);
        assert_eq!(areas.as_slice(), &[Rect::new(0, 0, 20, 10)]);
        // Mostly overlapping.
        areas.add(Rect::new(2, 2, 20, 10), SCREEN);
        assert_eq!(areas.as_slice(), &[Rect::new(0, 0, 22, 12)]);
        // Inside what's there already.
        areas.add(Rect::new(5, 5, 2, 2), SCREEN);
        assert_eq!(areas.as_slice(), &[Rect::new(0, 0, 22, 12)]);
    }

    #[test]
    fn a_merge_can_make_more_merges() {
        let mut areas = DirtyAreas::<4>::new();
        areas.add(Rect::new(0, 0, 10, 10), SCREEN);
        areas.add(Rect::new(20, 0, 10, 10), SCREEN);
        assert_eq!(areas.as_slice().len(), 2);
        // The gap between them: now all three are one.
        areas.add(Rect::new(10, 0, 10, 10), SCREEN);
        assert_eq!(areas.as_slice(), &[Rect::new(0, 0, 30, 10)]);
    }

    #[test]
    fn whats_off_the_screen_is_dropped_and_a_full_set_still_covers_everything() {
        let mut areas = DirtyAreas::<4>::new();
        areas.add(Rect::new(-50, -50, 10, 10), SCREEN);
        assert!(areas.is_empty());
        areas.add(Rect::new(310, 230, 50, 50), SCREEN);
        assert_eq!(areas.as_slice(), &[Rect::new(310, 230, 10, 10)]);
        let spots = [(0, 0), (100, 0), (0, 100), (100, 100), (200, 50), (50, 200), (250, 150)];
        for (x, y) in spots {
            areas.add(Rect::new(x, y, 5, 5), SCREEN);
        }
        assert!(areas.as_slice().len() <= 4);
        for (x, y) in spots {
            assert!(covered(&areas, x, y) && covered(&areas, x + 4, y + 4), "{x} {y}");
        }
        assert!(covered(&areas, 315, 235));
    }

    #[test]
    fn a_big_change_takes_in_the_small_ones_it_covers() {
        let mut areas = DirtyAreas::<4>::new();
        areas.add(Rect::new(10, 10, 5, 5), SCREEN);
        areas.add(Rect::new(100, 100, 5, 5), SCREEN);
        areas.add(Rect::new(0, 0, 200, 200), SCREEN);
        assert_eq!(areas.as_slice(), &[Rect::new(0, 0, 200, 200)]);
    }
}
