//! Profile pictures: the signed-in user's own, and other people's.
//!
//! Whoever hosts one learns the user's network address. The user chose the host of their own, but
//! anyone can be the host of someone else's, so those can be turned off: see
//! [`other_pictures`](crate::other_pictures). The reader finds each address in that person's
//! profile, downloads the file and hands over a finished [`Picture`]. No address ever leaves this
//! crate, so no view can load one.
//!
//! The file can hold anything, so everything about it is limited: see [`Picture::make`] and
//! `Network::download`.

use std::fmt;
use std::io::Cursor;
use std::sync::Arc;

use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};
use serde_json::{Map, Value};
use url::Url;

mod download;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use download::Network;

/// The longest address to accept, in bytes.
const LONGEST_ADDRESS: usize = 2048;
/// The most pixels to open: more than most phones take, and about 100 MB at four bytes each.
const MOST_PIXELS: u64 = 24_000_000;
const LONGEST_SIDE: u32 = 8192;
/// The most memory for opening one, in bytes.
const MOST_MEMORY: u64 = 128 * 1024 * 1024;

/// Where someone's picture is. Only an address that may be loaded can be one of these.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Address(Url);

impl Address {
    /// `None` unless it is an `https` address without a user name or password.
    pub fn parse(address: &str) -> Option<Self> {
        let address = address.trim();
        if address.len() > LONGEST_ADDRESS {
            return None;
        }
        Self::check(Url::parse(address).ok()?)
    }

    /// The address in the content of a kind 0 event, if it has one that may be loaded.
    pub fn in_profile(content: &str) -> Option<Self> {
        let fields: Map<String, Value> = serde_json::from_str(content).ok()?;
        Self::parse(fields.get("picture")?.as_str()?)
    }

    /// Where this address says the picture is instead.
    fn moved_to(&self, location: &str) -> Option<Self> {
        if location.len() > LONGEST_ADDRESS {
            return None;
        }
        Self::check(self.0.join(location).ok()?)
    }

    fn check(mut url: Url) -> Option<Self> {
        // Never sent to the host, so two that differ only in this are the same.
        url.set_fragment(None);
        let is_usable = url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none();
        is_usable.then_some(Self(url))
    }

    /// The address as text, on one line.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// A picture ready to show: a small square with rounded corners.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    image: Arc<RgbaImage>,
}

impl Picture {
    /// The width and height of the user's own, in pixels. Enough for the largest avatar on a screen
    /// at three times the usual scale.
    pub const SIZE: u32 = 256;
    /// The same for other people's. Enough for twice the usual scale. There are many, so they are
    /// smaller to save memory.
    pub const SMALL: u32 = 144;
    /// How round the corners are, as a part of the width.
    pub const CORNER: f32 = 0.25;

    /// Takes pixels laid out as [`Self::pixels`] gives them. `None` if there are too few or too
    /// many
    /// for a picture this wide.
    #[must_use]
    pub fn from_pixels(side: u32, pixels: Vec<u8>) -> Option<Self> {
        if pixels.len() != side as usize * side as usize * 4 {
            return None;
        }
        let image = Arc::new(RgbaImage::from_raw(side, side, pixels)?);
        Some(Self { image })
    }

    /// The width, which is also the height, in pixels.
    #[must_use]
    pub fn side(&self) -> u32 {
        self.image.width()
    }

    /// The pixels from the top left: red, green, blue and opacity, one byte each.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        self.image.as_raw()
    }

    /// Makes one this wide from a downloaded file. `None` if it is not a picture of a supported type, is
    /// damaged or is too large. Takes up to half a second, so call it off the main threads.
    pub(crate) fn make(file: &[u8], side: u32) -> Option<Self> {
        let mut decoder = decoder(file)?;
        // Few pictures say, and a mistake in it should not cost the user the picture.
        let turn = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let picture = DynamicImage::from_decoder(decoder).ok()?;
        // The middle square is the same whichever way it is turned, so turn the small one.
        let mut picture = picture.resize_to_fill(side, side, FilterType::Triangle);
        picture.apply_orientation(turn);
        let mut image = picture.into_rgba8();
        round_corners(&mut image);
        Some(Self {
            image: Arc::new(image),
        })
    }

    /// The picture as a PNG, with nothing else from the original file.
    pub(crate) fn to_png(&self) -> Option<Vec<u8>> {
        let mut png = Cursor::new(Vec::new());
        self.image.write_to(&mut png, ImageFormat::Png).ok()?;
        Some(png.into_inner())
    }

    /// Reads back what [`Self::to_png`] made of one this wide.
    pub(crate) fn from_png(png: &[u8], side: u32) -> Option<Self> {
        let decoder = decoder(png)?;
        if decoder.dimensions() != (side, side) {
            return None;
        }
        let image = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
        Some(Self {
            image: Arc::new(image),
        })
    }
}

impl fmt::Debug for Picture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Picture")
    }
}

/// Reads only the start of the file, and refuses one that would open too large.
fn decoder(file: &[u8]) -> Option<impl ImageDecoder + '_> {
    // By what is in it. Its name and what the host calls it can both be wrong.
    let mut reader = ImageReader::new(Cursor::new(file))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(LONGEST_SIDE);
    limits.max_image_height = Some(LONGEST_SIDE);
    limits.max_alloc = Some(MOST_MEMORY);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    let is_small_enough = u64::from(width) * u64::from(height) <= MOST_PIXELS
        && decoder.total_bytes() <= MOST_MEMORY
        && width > 0
        && height > 0;
    is_small_enough.then_some(decoder)
}

/// Makes the corners see-through. Done here because the drawing library rounds pictures
/// differently from everything else when there is no graphics card.
// A few hundred pixels fit in an `f32`, and opacity stays between 0 and 255.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn round_corners(image: &mut RgbaImage) {
    let size = image.width() as f32;
    let radius = size * Picture::CORNER;
    // How far into a corner's square a pixel's middle is.
    let into = |place: u32| {
        let middle = place as f32 + 0.5;
        (radius - middle).max(middle - (size - radius)).max(0.0)
    };
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let inside = (radius - into(x).hypot(into(y)) + 0.5).clamp(0.0, 1.0);
        pixel.0[3] = (f32::from(pixel.0[3]) * inside).round() as u8;
    }
}
