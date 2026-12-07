//! Nodyn panel applet.

mod applet;

fn main() -> cosmic::iced::Result {
    cosmic::applet::run::<applet::Applet>(())
}
