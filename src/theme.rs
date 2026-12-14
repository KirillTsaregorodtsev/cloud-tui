use ratatui::{buffer::Buffer, style::Color};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Theme {
    #[default]
    Terminal,
    Nord,
    Dracula,
}

impl Theme {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Terminal => "Terminal",
            Self::Nord => "Nord",
            Self::Dracula => "Dracula",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Terminal => Self::Nord,
            Self::Nord => Self::Dracula,
            Self::Dracula => Self::Terminal,
        }
    }

    pub fn apply(self, buffer: &mut Buffer) {
        let palette = match self {
            Self::Terminal => return,
            Self::Nord => NORD,
            Self::Dracula => DRACULA,
        };
        for cell in &mut buffer.content {
            cell.fg = palette.foreground(cell.fg);
            cell.bg = match cell.bg {
                Color::Reset => palette.background,
                Color::DarkGray => palette.selection,
                other => palette.foreground(other),
            };
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    background: Color,
    selection: Color,
    text: Color,
    secondary: Color,
    muted: Color,
    accent: Color,
    info: Color,
    pink: Color,
    good: Color,
    warning: Color,
    bad: Color,
    orange: Color,
}

impl Palette {
    fn foreground(self, color: Color) -> Color {
        match color {
            Color::Reset | Color::White => self.text,
            Color::Black => self.background,
            Color::Gray => self.secondary,
            Color::DarkGray => self.muted,
            Color::Cyan => self.accent,
            Color::LightCyan => self.info,
            Color::Magenta | Color::LightMagenta => self.pink,
            Color::Green | Color::LightGreen => self.good,
            Color::Yellow | Color::LightYellow => self.warning,
            Color::Red | Color::LightRed => self.bad,
            Color::Rgb(255, 156, 73) => self.orange,
            other => other,
        }
    }
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

// https://www.nordtheme.com/docs/colors-and-palettes/
const NORD: Palette = Palette {
    background: rgb(0x2E3440),
    selection: rgb(0x434C5E),
    text: rgb(0xECEFF4),
    secondary: rgb(0xD8DEE9),
    muted: rgb(0xA2AFC4),
    accent: rgb(0x88C0D0),
    info: rgb(0x8FBCBB),
    pink: rgb(0xB48EAD),
    good: rgb(0xA3BE8C),
    warning: rgb(0xEBCB8B),
    bad: rgb(0xE08A91),
    orange: rgb(0xD08770),
};

// https://draculatheme.com/contribute
const DRACULA: Palette = Palette {
    background: rgb(0x282A36),
    selection: rgb(0x44475A),
    text: rgb(0xF8F8F2),
    secondary: rgb(0xE3E4EC),
    muted: rgb(0xA2ABD0),
    accent: rgb(0xBD93F9),
    info: rgb(0x8BE9FD),
    pink: rgb(0xFF79C6),
    good: rgb(0x50FA7B),
    warning: rgb(0xF1FA8C),
    bad: rgb(0xFF5555),
    orange: rgb(0xFFB86C),
};

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn themes_cover_background_selection_and_each_status() {
        for (theme, palette) in [(Theme::Nord, NORD), (Theme::Dracula, DRACULA)] {
            let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));
            for (cell, color) in buf.content.iter_mut().zip([
                Color::LightGreen,
                Color::Yellow,
                Color::Red,
                Color::Rgb(255, 156, 73),
            ]) {
                cell.fg = color;
            }
            buf.content[0].bg = Color::DarkGray;
            assert_ne!(palette.good, palette.warning);
            assert_ne!(palette.bad, palette.orange);
            theme.apply(&mut buf);
            assert_eq!(
                buf.content.iter().map(|c| c.fg).collect::<Vec<_>>(),
                [palette.good, palette.warning, palette.bad, palette.orange],
            );
            assert_eq!(buf.content[0].bg, palette.selection);
            assert_eq!(buf.content[1].bg, palette.background);
            let before = buf.clone();
            Theme::Terminal.apply(&mut buf);
            assert_eq!(buf, before);
        }
    }
}
