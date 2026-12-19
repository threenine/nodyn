//! The threenine look for the app window: corporate palette and Open Sans.
//!
//! Colours come from the threenine corporate palette (Tailwind's orange and neutral
//! scales). The greys are pure neutrals, never blue-tinted. The applet does not use
//! this: it keeps the panel's theme so it sits with the other applets.

use std::borrow::Cow;
use std::sync::Arc;

use cosmic::cosmic_theme::palette::{Srgb, Srgba};
use cosmic::cosmic_theme::{ThemeBuilder, ThemeMode};

/// The brand typeface. Bundled, so it looks the same where it is not installed.
pub const FONT_FAMILY: &str = "Open Sans";

/// Open Sans in the weights libcosmic's text styles use (Apache-2.0, see
/// `resources/fonts/LICENSE-Apache-2.0`).
pub const FONTS: [&[u8]; 3] = [
    include_bytes!("../../../resources/fonts/OpenSans-Regular.ttf"),
    include_bytes!("../../../resources/fonts/OpenSans-Semibold.ttf"),
    include_bytes!("../../../resources/fonts/OpenSans-Bold.ttf"),
];

/// Corporate Orange, `orange-500`: the accent on dark grounds.
const ORANGE_500: u32 = 0x00f9_7316;
/// `orange-700`: the accent on light grounds. `orange-500` fails WCAG AA there.
const ORANGE_700: u32 = 0x00c2_410c;
/// Corporate Black, `neutral-900`: the one dark ground.
const NEUTRAL_900: u32 = 0x0017_1717;
/// Corporate Charcoal, `neutral-800`: raised panels on the dark ground.
const NEUTRAL_800: u32 = 0x0026_2626;
/// Corporate Cream, `orange-50`: the light ground.
const ORANGE_50: u32 = 0x00ff_f7ed;
/// Corporate White: panels on cream.
const WHITE: u32 = 0x00ff_ffff;
/// A pure grey, so the neutral scale carries no blue tint.
const NEUTRAL_500: u32 = 0x0073_7373;

/// The threenine theme for the given mode.
pub fn brand(is_dark: bool) -> cosmic::Theme {
    let builder = if is_dark {
        ThemeBuilder::dark()
            .bg_color(rgba(NEUTRAL_900))
            .primary_container_bg(rgba(NEUTRAL_800))
            .accent(rgb(ORANGE_500))
    } else {
        ThemeBuilder::light()
            .bg_color(rgba(ORANGE_50))
            .primary_container_bg(rgba(WHITE))
            .accent(rgb(ORANGE_700))
    };
    let theme = builder
        .neutral_tint(rgb(NEUTRAL_500))
        .font(FONT_FAMILY)
        .build();
    cosmic::Theme::custom(Arc::new(theme))
}

/// The threenine theme matching the system's light/dark setting at startup. Defaults
/// to dark, the brand's main ground, if the setting cannot be read.
pub fn brand_for_system() -> cosmic::Theme {
    let is_dark = ThemeMode::config()
        .and_then(|config| ThemeMode::is_dark(&config))
        .unwrap_or(true);
    brand(is_dark)
}

/// Tasks that load the bundled fonts.
pub fn load_fonts<M: Send + 'static>() -> cosmic::Task<cosmic::Action<M>> {
    cosmic::Task::batch(FONTS.map(|bytes| cosmic::iced::font::load(Cow::Borrowed(bytes)).discard()))
}

fn rgb(hex: u32) -> Srgb {
    let [_, r, g, b] = hex.to_be_bytes();
    Srgb::new(r, g, b).into_format()
}

fn rgba(hex: u32) -> Srgba {
    let Srgb {
        red, green, blue, ..
    } = rgb(hex);
    Srgba::new(red, green, blue, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance of an sRGB colour.
    fn luminance(hex: u32) -> f32 {
        let c = rgb(hex);
        let channel = |v: f32| {
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(c.red) + 0.7152 * channel(c.green) + 0.0722 * channel(c.blue)
    }

    fn contrast(a: u32, b: u32) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn hex_converts_exactly() {
        let c: Srgb<u8> = rgb(ORANGE_500).into_format();
        assert_eq!((c.red, c.green, c.blue), (0xf9, 0x73, 0x16));
    }

    #[test]
    fn accents_pass_wcag_aa_on_their_ground() {
        assert!(contrast(ORANGE_500, NEUTRAL_900) >= 4.5);
        assert!(contrast(ORANGE_700, ORANGE_50) >= 4.5);
        assert!(contrast(ORANGE_700, WHITE) >= 4.5);
    }

    #[test]
    fn themes_use_the_brand_grounds_and_font() {
        let dark = brand(true);
        let dark = dark.cosmic();
        assert!(dark.is_dark);
        assert_eq!(dark.font.family, FONT_FAMILY);

        let light = brand(false);
        assert!(!light.cosmic().is_dark);
    }

    #[test]
    fn bundled_fonts_are_truetype() {
        for font in FONTS {
            assert_eq!(&font[..4], &[0, 1, 0, 0]);
        }
    }
}
