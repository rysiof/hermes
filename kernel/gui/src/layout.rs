//! Where widgets go: at a place in their parent, or in a row or column the parent lays out, as CSS's flexbox and
//! LVGL's flex layout do. Sizes are in pixels, the content's own, a share of the parent, or a share of what's left.

/// A width or height.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    Px(i32),
    /// What the widget's content needs: its text, or its kind's usual size.
    Content,
    /// Percent of the parent's content box.
    Pct(u8),
    /// A share, by this weight, of the room a flex parent has left along its direction. Anywhere else, or across a
    /// flex direction, it's all the room there is.
    Grow(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Row,
    Column,
}

/// Along the direction, where the children go if they don't fill it; across it, where each one goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Start,
    Center,
    End,
    /// Along: the first at the start, the last at the end, and the room between shared out.
    SpaceBetween,
    /// Along: the same room before, between and after each.
    SpaceEvenly,
    /// Across: as wide as the parent.
    Stretch,
}

/// A container laying its children out in a line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Flex {
    pub direction: Direction,
    pub gap: i32,
    pub main: Align,
    pub cross: Align,
}

impl Flex {
    pub const fn row() -> Self {
        Flex {
            direction: Direction::Row,
            gap: 8,
            main: Align::Start,
            cross: Align::Center,
        }
    }

    pub const fn column() -> Self {
        Flex {
            direction: Direction::Column,
            gap: 8,
            main: Align::Start,
            cross: Align::Start,
        }
    }

    pub const fn gap(mut self, gap: i32) -> Self {
        self.gap = gap;
        self
    }

    pub const fn main(mut self, align: Align) -> Self {
        self.main = align;
        self
    }

    pub const fn cross(mut self, align: Align) -> Self {
        self.cross = align;
        self
    }
}

/// Where in its parent a widget is, and its size. `x` and `y` count only where the parent isn't flex.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub w: Size,
    pub h: Size,
}

impl Place {
    pub const fn at(x: i32, y: i32, w: Size, h: Size) -> Self {
        Place { x, y, w, h }
    }

    pub const fn sized(w: Size, h: Size) -> Self {
        Place { x: 0, y: 0, w, h }
    }

    pub const CONTENT: Place = Place::sized(Size::Content, Size::Content);
}

/// A size in `room`, given what the content would like.
pub fn resolve(size: Size, room: i32, content: i32) -> i32 {
    match size {
        Size::Px(px) => px,
        Size::Content => content,
        Size::Pct(pct) => room * i32::from(pct) / 100,
        Size::Grow(_) => room,
    }
    .max(0)
}

/// Where along a line `count` children of total length `used` start, and the room added after each, for an
/// alignment, in a line `room` long with `gap` between them.
pub fn distribute(main: Align, room: i32, used: i32, count: i32, gap: i32) -> (i32, i32) {
    let free = (room - used - gap * (count - 1).max(0)).max(0);
    match main {
        Align::Start | Align::Stretch => (0, gap),
        Align::Center => (free / 2, gap),
        Align::End => (free, gap),
        Align::SpaceBetween if count > 1 => (0, gap + free / (count - 1)),
        Align::SpaceBetween => (0, gap),
        Align::SpaceEvenly => (free / (count + 1), gap + free / (count + 1)),
    }
}

/// Where across a line of `room` a child of `size` goes.
pub fn cross_offset(cross: Align, room: i32, size: i32) -> i32 {
    match cross {
        Align::Center => (room - size) / 2,
        Align::End => room - size,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_resolve_against_the_room_there_is() {
        assert_eq!(resolve(Size::Px(30), 100, 5), 30);
        assert_eq!(resolve(Size::Content, 100, 5), 5);
        assert_eq!(resolve(Size::Pct(25), 200, 5), 50);
        assert_eq!(resolve(Size::Grow(1), 200, 5), 200);
    }

    #[test]
    fn room_left_over_goes_where_the_alignment_says() {
        // Three of 20 in 100 with a gap of 5: 30 left over.
        assert_eq!(distribute(Align::Start, 100, 60, 3, 5), (0, 5));
        assert_eq!(distribute(Align::Center, 100, 60, 3, 5), (15, 5));
        assert_eq!(distribute(Align::End, 100, 60, 3, 5), (30, 5));
        assert_eq!(distribute(Align::SpaceBetween, 100, 60, 3, 5), (0, 20));
        assert_eq!(distribute(Align::SpaceEvenly, 100, 60, 3, 5), (7, 12));
        assert_eq!(cross_offset(Align::Center, 50, 10), 20);
        assert_eq!(cross_offset(Align::End, 50, 10), 40);
    }
}
