use iced::Color;
use muxdock_theme::Color as ThemeColor;

pub trait ToIced {
    fn to_iced(self) -> Color;
}

impl ToIced for ThemeColor {
    fn to_iced(self) -> Color {
        Color::from_rgba(self.r, self.g, self.b, self.a)
    }
}
