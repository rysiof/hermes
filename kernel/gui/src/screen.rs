//! A screen: its widgets, what of it needs drawing again, and what input does to it.
//!
//! Widgets live in an array, in the order they were added, which is the order they're drawn in: a parent is always
//! added before its children, so it's under them, and a child is clipped to its parent. Every change goes through
//! the screen, which marks what it touched as dirty; `render` draws only that, a strip at a time, into a buffer of
//! whatever size the caller has, and hands each strip to `flush` for a display to show.

use crate::anim::{Anim, Prop};
use crate::buf::{ColorFormat, DrawBuf, TooSmall};
use crate::dirty::DirtyAreas;
use crate::geom::{Point, Rect};
use crate::input::{Input, Key};
use crate::layout::{Align, Direction, Flex, Place, Size, cross_offset, distribute, resolve};
use crate::style::{Style, Theme};
use crate::widget::{Kind, Text, Widget, chart_push};

/// Which widget, on its screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub struct Id(u8);

impl Id {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// What happened to a widget, for the application to act on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Pressed,
    Released,
    /// Pressed and released on it, or Enter while it had focus.
    Clicked,
    /// A slider moved, a checkbox toggled, a list's choice changed.
    ValueChanged,
    Focused,
    Defocused,
}

/// No room for another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Full;

const DIRTY_AREAS: usize = 8;
const EVENTS: usize = 16;
const ANIMS: usize = 8;

pub struct Screen<const N: usize> {
    widgets: [Widget; N],
    len: usize,
    theme: Theme,
    width: i32,
    height: i32,
    dirty: DirtyAreas<DIRTY_AREAS>,
    layout_needed: bool,
    events: [(Id, Event); EVENTS],
    events_head: usize,
    events_len: usize,
    events_lost: u32,
    pressed_on: Option<Id>,
    pointer_down: bool,
    focused: Option<Id>,
    anims: [Option<Anim>; ANIMS],
}

impl<const N: usize> Screen<N> {
    /// A screen of this size, all of which needs drawing.
    pub fn new(width: i32, height: i32, theme: Theme) -> Self {
        let mut screen = Screen {
            widgets: [Widget::new(Kind::Container, None, Place::CONTENT); N],
            len: 0,
            theme,
            width,
            height,
            dirty: DirtyAreas::new(),
            layout_needed: true,
            events: [(Id(0), Event::Pressed); EVENTS],
            events_head: 0,
            events_len: 0,
            events_lost: 0,
            pressed_on: None,
            pointer_down: false,
            focused: None,
            anims: [None; ANIMS],
        };
        screen.invalidate_all();
        screen
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Another theme, for everything.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        self.layout_needed = true;
        self.invalidate_all();
    }

    /// Adds a widget, on top of what's there, in `parent` or on the screen itself.
    pub fn add(&mut self, kind: Kind, parent: Option<Id>, place: Place) -> Result<Id, Full> {
        if self.len == N || self.len > usize::from(u8::MAX) {
            return Err(Full);
        }
        let parent = parent.map(|id| id.0).filter(|&index| usize::from(index) < self.len);
        self.widgets[self.len] = Widget::new(kind, parent, place);
        self.len += 1;
        self.layout_needed = true;
        Ok(Id(self.len as u8 - 1))
    }

    pub fn widget(&self, id: Id) -> &Widget {
        &self.widgets[id.index()]
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// What's to be drawn again. Empty once `render` has drawn it.
    pub fn dirty(&self) -> &[Rect] {
        self.dirty.as_slice()
    }

    pub fn invalidate(&mut self, rect: Rect) {
        let bounds = self.bounds();
        self.dirty.add(rect, bounds);
    }

    pub fn invalidate_all(&mut self) {
        self.invalidate(self.bounds());
    }

    /// Changes a widget with `change`, and redraws it where it was and, after layout, where it is.
    pub fn update(&mut self, id: Id, change: impl FnOnce(&mut Widget)) {
        let before = self.widgets[id.index()];
        let was = self.visible_area(id.index());
        change(&mut self.widgets[id.index()]);
        let after = self.widgets[id.index()];
        if before == after {
            return;
        }
        self.invalidate(was);
        if before.place != after.place
            || before.flex != after.flex
            || before.hidden != after.hidden
            || before.style != after.style
            || self.content_size_of(&before) != self.content_size_of(&after)
        {
            self.layout_needed = true;
        }
        let area = self.visible_area(id.index());
        self.invalidate(area);
    }

    fn content_size_of(&self, widget: &Widget) -> (i32, i32) {
        widget.content_size(&self.theme)
    }

    // The common changes.

    pub fn set_text(&mut self, id: Id, text: &str) {
        self.update(id, |w| match &mut w.kind {
            Kind::Label { text: t, .. } | Kind::Button { text: t } | Kind::Checkbox { text: t, .. } => {
                *t = Text::new(text)
            }
            _ => {}
        });
    }

    /// For a slider or bar. Kept within its range.
    pub fn set_value(&mut self, id: Id, value: i32) {
        self.update(id, |w| match &mut w.kind {
            Kind::Slider { min, max, value: v, .. } | Kind::Bar { min, max, value: v } => *v = value.clamp(*min, *max),
            _ => {}
        });
    }

    pub fn value(&self, id: Id) -> Option<i32> {
        match self.widget(id).kind {
            Kind::Slider { value, .. } | Kind::Bar { value, .. } => Some(value),
            _ => None,
        }
    }

    pub fn set_step(&mut self, id: Id, step: i32) {
        self.update(id, |w| {
            if let Kind::Slider { step: s, .. } = &mut w.kind {
                *s = step.max(1);
            }
        });
    }

    pub fn set_checked(&mut self, id: Id, checked: bool) {
        self.update(id, |w| {
            if let Kind::Checkbox { checked: c, .. } = &mut w.kind {
                *c = checked;
            }
        });
    }

    pub fn checked(&self, id: Id) -> Option<bool> {
        match self.widget(id).kind {
            Kind::Checkbox { checked, .. } => Some(checked),
            _ => None,
        }
    }

    pub fn select(&mut self, id: Id, row: Option<u8>) {
        self.update(id, |w| {
            if let Kind::List { items, selected } = &mut w.kind {
                *selected = row.filter(|&row| usize::from(row) < items.len());
            }
        });
    }

    pub fn selected(&self, id: Id) -> Option<u8> {
        match self.widget(id).kind {
            Kind::List { selected, .. } => selected,
            _ => None,
        }
    }

    /// A chart's next point, pushing its oldest out when full.
    pub fn chart_push(&mut self, id: Id, value: i16) {
        self.update(id, |w| {
            if let Kind::Chart { points, len, .. } = &mut w.kind {
                chart_push(points, len, value);
            }
        });
    }

    pub fn set_hidden(&mut self, id: Id, hidden: bool) {
        self.update(id, |w| w.hidden = hidden);
    }

    pub fn set_disabled(&mut self, id: Id, disabled: bool) {
        self.update(id, |w| w.disabled = disabled);
    }

    pub fn set_flex(&mut self, id: Id, flex: Flex) {
        self.update(id, |w| w.flex = Some(flex));
    }

    pub fn set_place(&mut self, id: Id, place: Place) {
        self.update(id, |w| w.place = place);
    }

    pub fn set_style(&mut self, id: Id, style: Style) {
        self.update(id, |w| w.style = Some(style));
    }

    // Layout.

    /// Places every widget, if anything's changed that could move one, and redraws what moved.
    pub fn layout(&mut self) {
        if !self.layout_needed {
            return;
        }
        self.layout_needed = false;
        let mut areas = [Rect::EMPTY; N];
        self.layout_children(None, self.bounds(), None, &mut areas);
        for index in 0..self.len {
            let widget = &self.widgets[index];
            if widget.hidden || areas[index].is_empty() && widget.area.is_empty() {
                continue;
            }
            let content = areas[index].inset(widget.base_style(&self.theme).pad);
            let flex = widget.flex;
            self.layout_children(Some(index as u8), content, flex, &mut areas);
        }
        for (index, area) in areas.iter().enumerate().take(self.len) {
            let old = self.visible_area(index);
            if self.widgets[index].area != *area {
                self.invalidate(old);
                self.widgets[index].area = *area;
                let new = self.visible_area(index);
                self.invalidate(new);
            }
        }
    }

    fn layout_children(&self, parent: Option<u8>, content: Rect, flex: Option<Flex>, areas: &mut [Rect; N]) {
        let children = || (0..self.len).filter(move |&i| self.widgets[i].parent == parent && !self.widgets[i].hidden);
        let Some(flex) = flex else {
            for index in children() {
                let widget = &self.widgets[index];
                let (cw, ch) = widget.content_size(&self.theme);
                let place = widget.place;
                let w = resolve(place.w, content.w - place.x, cw);
                let h = resolve(place.h, content.h - place.y, ch);
                areas[index] = Rect::new(content.x + place.x, content.y + place.y, w, h);
            }
            return;
        };
        let row = flex.direction == Direction::Row;
        let (main_room, cross_room) = if row {
            (content.w, content.h)
        } else {
            (content.h, content.w)
        };
        let (mut used, mut weights, mut count) = (0, 0, 0);
        for index in children() {
            let widget = &self.widgets[index];
            let (cw, ch) = widget.content_size(&self.theme);
            let (size, content_main) = if row {
                (widget.place.w, cw)
            } else {
                (widget.place.h, ch)
            };
            match size {
                Size::Grow(weight) => weights += i32::from(weight.max(1)),
                _ => used += resolve(size, main_room, content_main),
            }
            count += 1;
        }
        let free = (main_room - used - flex.gap * (count - 1).max(0)).max(0);
        let (start, step) = if weights > 0 {
            (0, flex.gap)
        } else {
            distribute(flex.main, main_room, used, count, flex.gap)
        };
        let mut pos = start;
        let mut given = 0;
        let mut weights_left = weights;
        for index in children() {
            let widget = &self.widgets[index];
            let (cw, ch) = widget.content_size(&self.theme);
            let (main_size, cross_size, content_main, content_cross) = if row {
                (widget.place.w, widget.place.h, cw, ch)
            } else {
                (widget.place.h, widget.place.w, ch, cw)
            };
            let main = match main_size {
                Size::Grow(weight) => {
                    let weight = i32::from(weight.max(1));
                    weights_left -= weight;
                    // The last to grow gets what rounding left.
                    let share = if weights_left == 0 {
                        free - given
                    } else {
                        free * weight / weights
                    };
                    given += share;
                    share
                }
                size => resolve(size, main_room, content_main),
            };
            let cross = if flex.cross == Align::Stretch && matches!(cross_size, Size::Content | Size::Grow(_)) {
                cross_room
            } else {
                resolve(cross_size, cross_room, content_cross)
            };
            let across = cross_offset(flex.cross, cross_room, cross);
            areas[index] = if row {
                Rect::new(content.x + pos, content.y + across, main, cross)
            } else {
                Rect::new(content.x + across, content.y + pos, cross, main)
            };
            pos += main + step;
        }
    }

    /// Whether it and all it's in are shown.
    pub fn is_visible(&self, index: usize) -> bool {
        let mut at = Some(index as u8);
        while let Some(i) = at {
            let widget = &self.widgets[usize::from(i)];
            if widget.hidden {
                return false;
            }
            at = widget.parent;
        }
        true
    }

    /// What of it is on the screen: its area, clipped by everything it's in.
    pub fn visible_area(&self, index: usize) -> Rect {
        if !self.is_visible(index) {
            return Rect::EMPTY;
        }
        let mut area = self.widgets[index].area;
        let mut at = self.widgets[index].parent;
        while let Some(i) = at {
            area = area.intersect(&self.widgets[usize::from(i)].area);
            at = self.widgets[usize::from(i)].parent;
        }
        area.intersect(&self.bounds())
    }

    // Drawing.

    /// Draws what's dirty, in strips that fit in `buf`, giving each to `flush` with where it goes. Returns how many it
    /// flushed. A monochrome screen's strips start and end on whole bytes.
    pub fn render(
        &mut self,
        format: ColorFormat,
        buf: &mut [u8],
        mut flush: impl FnMut(Rect, &[u8]),
    ) -> Result<u32, TooSmall> {
        self.layout();
        let mut areas = [Rect::EMPTY; DIRTY_AREAS];
        let count = self.dirty.as_slice().len();
        areas[..count].copy_from_slice(self.dirty.as_slice());
        self.dirty.clear();
        let mut flushed = 0;
        for area in &areas[..count] {
            let mut area = *area;
            if format == ColorFormat::Mono {
                let x1 = area.x & !7;
                let x2 = ((area.right() + 7) & !7).min(self.width);
                area = Rect::from_corners(x1, area.y, x2, area.bottom());
            }
            let rows = format.rows_in(area.w as usize, buf.len()) as i32;
            if rows == 0 {
                return Err(TooSmall);
            }
            let mut y = area.y;
            while y < area.bottom() {
                let strip = Rect::new(area.x, y, area.w, rows.min(area.bottom() - y));
                let mut draw = DrawBuf::new(buf, format, strip)?;
                self.draw_into(&mut draw);
                flush(strip, draw.bytes());
                flushed += 1;
                y += strip.h;
            }
        }
        Ok(flushed)
    }

    /// Everything that's in the buffer's area, drawn into it.
    pub fn draw_into(&self, buf: &mut DrawBuf) {
        buf.fill(self.bounds(), self.theme.screen, 255);
        for index in 0..self.len {
            let area = self.visible_area(index);
            if !area.intersects(&buf.clip()) {
                continue;
            }
            let clip = buf.set_clip(buf.clip().intersect(&area));
            self.widgets[index].draw(buf, &self.theme);
            buf.set_clip(clip);
        }
    }

    // Input.

    /// What a press at `at` is on: the topmost widget that takes input there, if it's not disabled.
    pub fn hit_test(&self, at: Point) -> Option<Id> {
        for index in (0..self.len).rev() {
            let widget = &self.widgets[index];
            if widget.kind.is_interactive() && self.visible_area(index).contains(at) {
                return (!widget.disabled).then_some(Id(index as u8));
            }
        }
        None
    }

    fn push_event(&mut self, id: Id, event: Event) {
        if self.events_len == EVENTS {
            self.events_lost += 1;
            return;
        }
        self.events[(self.events_head + self.events_len) % EVENTS] = (id, event);
        self.events_len += 1;
    }

    /// The oldest event not yet taken.
    pub fn next_event(&mut self) -> Option<(Id, Event)> {
        if self.events_len == 0 {
            return None;
        }
        let event = self.events[self.events_head];
        self.events_head = (self.events_head + 1) % EVENTS;
        self.events_len -= 1;
        Some(event)
    }

    /// How many events there was no room for.
    pub fn events_lost(&self) -> u32 {
        self.events_lost
    }

    /// Input from a device, keys going to what has focus. Focus moves only through a `Group`, so `Next` and `Prev`
    /// do nothing here.
    pub fn input(&mut self, input: Input) {
        match input {
            Input::Pointer { at, pressed } => self.pointer(at, pressed),
            Input::Key(key) => self.key(key),
        }
    }

    /// The pointer is at `at`, and pressed or not.
    pub fn pointer(&mut self, at: Point, pressed: bool) {
        let was_down = self.pointer_down;
        self.pointer_down = pressed;
        match (was_down, pressed) {
            (false, true) => {
                let Some(id) = self.hit_test(at) else { return };
                self.pressed_on = Some(id);
                self.update(id, |w| w.pressed = true);
                self.push_event(id, Event::Pressed);
                if self.widgets[id.index()].focusable {
                    self.focus(Some(id));
                }
                self.drag(id, at);
            }
            (true, true) => {
                let Some(id) = self.pressed_on else { return };
                let inside = self.visible_area(id.index()).contains(at);
                if matches!(self.widgets[id.index()].kind, Kind::Slider { .. }) {
                    self.drag(id, at);
                } else {
                    self.update(id, |w| w.pressed = inside);
                }
            }
            (true, false) => {
                let Some(id) = self.pressed_on.take() else { return };
                let inside = self.visible_area(id.index()).contains(at);
                self.update(id, |w| w.pressed = false);
                self.push_event(id, Event::Released);
                if inside {
                    self.activate(id);
                }
            }
            (false, false) => {}
        }
    }

    /// A press at `at`, or a drag to it.
    fn drag(&mut self, id: Id, at: Point) {
        let widget = self.widgets[id.index()];
        match widget.kind {
            Kind::Slider { value, .. } => {
                if let Some(new) = widget.slider_value_at(at.x)
                    && new != value
                {
                    self.set_value(id, new);
                    self.push_event(id, Event::ValueChanged);
                }
            }
            Kind::List { selected, .. } => {
                let row = widget.list_row_at(&self.theme, at.y);
                if row.is_some() && row != selected {
                    self.select(id, row);
                    self.push_event(id, Event::ValueChanged);
                }
            }
            _ => {}
        }
    }

    /// What a click, or Enter, does.
    fn activate(&mut self, id: Id) {
        match self.widgets[id.index()].kind {
            Kind::Checkbox { checked, .. } => {
                self.set_checked(id, !checked);
                self.push_event(id, Event::ValueChanged);
                self.push_event(id, Event::Clicked);
            }
            Kind::Button { .. } | Kind::List { .. } => self.push_event(id, Event::Clicked),
            _ => {}
        }
    }

    /// A key, to what has focus.
    pub fn key(&mut self, key: Key) {
        let Some(id) = self.focused else { return };
        let widget = self.widgets[id.index()];
        if widget.disabled {
            return;
        }
        match (widget.kind, key) {
            (_, Key::Enter) => self.activate(id),
            (Kind::Slider { value, step, .. }, Key::Left | Key::Down | Key::Right | Key::Up) => {
                let delta = if matches!(key, Key::Left | Key::Down) {
                    -step
                } else {
                    step
                };
                self.set_value(id, value + delta);
                if self.value(id) != Some(value) {
                    self.push_event(id, Event::ValueChanged);
                }
            }
            (Kind::List { items, selected }, Key::Up | Key::Down) => {
                let last = items.len().saturating_sub(1) as u8;
                let row = match (selected, key) {
                    (None, _) => 0,
                    (Some(row), Key::Up) => row.saturating_sub(1),
                    (Some(row), _) => (row + 1).min(last),
                };
                if !items.is_empty() && Some(row) != selected {
                    self.select(id, Some(row));
                    self.push_event(id, Event::ValueChanged);
                }
            }
            _ => {}
        }
    }

    /// What has focus.
    pub fn focused(&self) -> Option<Id> {
        self.focused
    }

    /// Gives focus to this, or to nothing.
    pub fn focus(&mut self, id: Option<Id>) {
        if self.focused == id {
            return;
        }
        if let Some(old) = self.focused.take() {
            self.update(old, |w| w.focused = false);
            self.push_event(old, Event::Defocused);
        }
        if let Some(new) = id {
            self.update(new, |w| w.focused = true);
            self.push_event(new, Event::Focused);
        }
        self.focused = id;
    }

    pub(crate) fn set_focusable(&mut self, id: Id) {
        self.widgets[id.index()].focusable = true;
    }

    // Animation.

    /// Starts an animation, instead of any of the same widget's same property.
    pub fn animate(&mut self, anim: Anim) -> Result<(), Full> {
        let same = |a: &Option<Anim>| a.is_some_and(|a| a.target == anim.target && a.prop == anim.prop);
        let slot = match self.anims.iter().position(same) {
            Some(slot) => slot,
            None => self.anims.iter().position(Option::is_none).ok_or(Full)?,
        };
        self.anims[slot] = Some(anim);
        Ok(())
    }

    pub fn is_animating(&self) -> bool {
        self.anims.iter().any(Option::is_some)
    }

    /// The time, in milliseconds: steps every animation to it.
    pub fn tick(&mut self, now_ms: u64) {
        for slot in 0..ANIMS {
            let Some(mut anim) = self.anims[slot] else { continue };
            let (value, done) = anim.value_at(now_ms);
            self.anims[slot] = (!done).then_some(anim);
            let id = Id(anim.target);
            if id.index() >= self.len {
                continue;
            }
            match anim.prop {
                Prop::Value => self.set_value(id, value),
                Prop::X => self.update(id, |w| w.place.x = value),
                Prop::Y => self.update(id, |w| w.place.y = value),
            }
        }
    }
}

/// Widgets that keys move focus between, in the order they were added, as LVGL's groups. A screen can have several,
/// and whichever has the keypad's input decides what `Next` and `Prev` go through.
pub struct Group<const M: usize> {
    members: [Id; M],
    len: usize,
    /// From the last back to the first, and the other way.
    pub wrap: bool,
}

impl<const M: usize> Default for Group<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const M: usize> Group<M> {
    pub const fn new() -> Self {
        Group {
            members: [Id(0); M],
            len: 0,
            wrap: true,
        }
    }

    /// A member, which clicking now also focuses.
    pub fn add<const N: usize>(&mut self, screen: &mut Screen<N>, id: Id) -> Result<(), Full> {
        if self.len == M {
            return Err(Full);
        }
        self.members[self.len] = id;
        self.len += 1;
        screen.set_focusable(id);
        Ok(())
    }

    pub fn members(&self) -> &[Id] {
        &self.members[..self.len]
    }

    /// Focus to the next that can take it, or the previous, from what has it now.
    pub fn focus_next<const N: usize>(&self, screen: &mut Screen<N>, forward: bool) {
        if self.len == 0 {
            return;
        }
        let current = screen
            .focused()
            .and_then(|id| self.members().iter().position(|&m| m == id));
        let mut at = current;
        for _ in 0..self.len {
            let next = match (at, forward) {
                (None, true) => 0,
                (None, false) => self.len - 1,
                (Some(i), true) if i + 1 < self.len => i + 1,
                (Some(i), false) if i > 0 => i - 1,
                (Some(_), _) if !self.wrap => return,
                (Some(_), true) => 0,
                (Some(_), false) => self.len - 1,
            };
            let id = self.members[next];
            let widget = screen.widget(id);
            if !widget.disabled && screen.is_visible(id.index()) {
                screen.focus(Some(id));
                return;
            }
            at = Some(next);
        }
    }

    /// A key: `Next` and `Prev` move focus within this group, and the rest go to what has it.
    pub fn key<const N: usize>(&self, screen: &mut Screen<N>, key: Key) {
        match key {
            Key::Next => self.focus_next(screen, true),
            Key::Prev => self.focus_next(screen, false),
            key => screen.key(key),
        }
    }

    /// Input from a device: keys through this group, and the pointer to the screen.
    pub fn input<const N: usize>(&self, screen: &mut Screen<N>, input: Input) {
        match input {
            Input::Key(key) => self.key(screen, key),
            pointer => screen.input(pointer),
        }
    }
}
