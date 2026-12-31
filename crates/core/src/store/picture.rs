//! The user's picture, in one file in their account's folder: its address on the first line, then
//! the picture as a PNG. In one file, so the two always belong together.

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use crate::picture::{Address, Picture};

const FILE_NAME: &str = "picture";
/// Holds the file while it is written.
const NEW_FILE_NAME: &str = "picture.new";
/// How long until the same address is worth another look.
const FRESH: Duration = Duration::from_hours(7 * 24);

#[derive(Debug)]
pub(crate) struct SavedPicture {
    pub picture: Picture,
    /// Whether it has been so long that there may be another one at the address by now.
    pub is_old: bool,
}

/// The saved picture, if it came from `address`. Any other is deleted.
pub(super) fn load(folder: &Path, address: Option<&Address>) -> Option<SavedPicture> {
    let saved = address.and_then(|address| read(folder, address));
    if saved.is_none()
        && let Err(error) = remove(folder)
    {
        eprintln!("nodyn: could not delete the old picture: {error}");
    }
    saved
}

fn read(folder: &Path, address: &Address) -> Option<SavedPicture> {
    let file = folder.join(FILE_NAME);
    let content = fs::read(&file).ok()?;
    let png = content
        .strip_prefix(address.as_str().as_bytes())?
        .strip_prefix(b"\n")?;
    let modified = fs::metadata(&file).and_then(|data| data.modified()).ok();
    // A time in the future means the clock was wrong.
    let age = modified.and_then(|time| time.elapsed().ok());
    Some(SavedPicture {
        picture: Picture::from_png(png, Picture::SIZE)?,
        is_old: age.is_none_or(|age| age >= FRESH),
    })
}

pub(super) fn save(folder: &Path, address: &Address, picture: &Picture) -> io::Result<()> {
    let png = picture
        .to_png()
        .ok_or_else(|| io::Error::other("it could not be written as a PNG"))?;
    let new = folder.join(NEW_FILE_NAME);
    fs::write(&new, [address.as_str().as_bytes(), b"\n", &png].concat())?;
    // All at once, so that stopping in between never leaves half a picture.
    fs::rename(new, folder.join(FILE_NAME))
}

pub(super) fn remove(folder: &Path) -> io::Result<()> {
    for name in [FILE_NAME, NEW_FILE_NAME] {
        match fs::remove_file(folder.join(name)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}
