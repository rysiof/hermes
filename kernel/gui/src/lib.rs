//! An embedded GUI, in the part LVGL plays for Zephyr: widgets on a screen, laid out, styled by a theme, drawn
//! anti-aliased into a buffer of a few rows and sent to a display a strip at a time, and driven by a pointer and keys.
//!
//! ```ignore
//! let mut screen: Screen<16> = Screen::new(320, 240, Theme::LIGHT);
//! let row = screen.add(Kind::Container, None, Place::at(0, 0, Size::Pct(100), Size::Px(60)))?;
//! screen.set_flex(row, Flex::row().main(Align::SpaceEvenly));
//! let minus = screen.add(Kind::button("-"), Some(row), Place::CONTENT)?;
//! let reading = screen.add(Kind::big_label("21.5°C"), Some(row), Place::CONTENT)?;
//! let mut keys: Group<4> = Group::new();
//! keys.add(&mut screen, minus)?;
//! loop {
//!     screen.tick(now_ms());                           // animations, by the kernel's tick
//!     screen.input(Input::Pointer { at, pressed });    // or keys.input(&mut screen, input)
//!     while let Some((id, event)) = screen.next_event() { /* ... */ }
//!     screen.render(ColorFormat::Rgb565, &mut strip, |area, pixels| display.write(area, pixels))?;
//! }
//! ```
//!
//! It's plain code with no Kconfig, no allocation and no floating point, so all of it runs on the host, and every target
//! draws exactly the same pixels: `hermes::gui` is what puts it on a display and its input. See DESIGN.md §7.45.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod anim;
pub mod buf;
pub mod color;
pub mod dirty;
pub mod draw;
pub mod font;
pub mod fonts;
pub mod geom;
pub mod input;
pub mod layout;
pub mod scenes;
pub mod screen;
pub mod style;
pub mod widget;

#[cfg(test)]
mod golden;

pub use anim::{Anim, Path, Prop};
pub use buf::{ColorFormat, DrawBuf, TooSmall};
pub use color::{Color, Opa};
pub use geom::{Point, Rect};
pub use input::{Calibration, Decoder, Input, Key};
pub use layout::{Align, Direction, Flex, Place, Size};
pub use screen::{Event, Full, Group, Id, Screen};
pub use style::{State, Style, Theme};
pub use widget::{Kind, Text, Widget};
