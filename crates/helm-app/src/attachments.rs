//! Photos and files attached to a message.
//!
//! A file stays where it is. The agent runs on this computer, so it gets a
//! link and reads as much of the file as it wants, however large that is.
//!
//! A picture goes to the agent itself, so Helm makes a copy that models take:
//! upright, not too large, in a format they know, and for a photo without
//! where it was taken. The copy, in Helm's data folder, is also what the
//! thread shows, whatever becomes of the original.

use std::fs::{self, File};
use std::io::{self, Cursor, ErrorKind, Read as _};
use std::path::{Path, PathBuf};

use gpui_kit::{ClipboardEntry, ClipboardItem};
use helm_acp::{FileLink, ImageFile};
use helm_core::{AttachedImage, Attachment};
use helm_remote::sync::unique_stamp;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader, Rgb, RgbImage};

/// The most that goes with one message.
pub const MOST: usize = 20;

const MB: u64 = 1_000_000;
/// The largest picture Helm opens, as a file and in pixels.
const LARGEST_FILE: u64 = 50 * MB;
const MOST_PIXELS: u64 = 120_000_000;
/// The longest side of the copy an agent gets. Models scale larger ones down
/// themselves, and Claude refuses them once a conversation has many.
const LONGEST_SIDE: u32 = 2000;
/// The largest copy: 5 MB, the most Claude takes, once it's text (Base64).
const LARGEST_COPY: usize = 3_700_000;
/// The longest side of what the thread shows.
const THUMBNAIL_SIDE: u32 = 640;

/// What a picture from the clipboard is called: it has no name of its own.
pub const PASTED: &str = "Pasted image";

/// What's on the clipboard to attach.
#[derive(Debug, PartialEq, Eq)]
pub enum Pasted {
    Files(Vec<PathBuf>),
    Picture(Vec<u8>),
}

/// What pasting `item` attaches. `None` when it's text, or a copied folder,
/// which pastes as its name: that's the text box's.
pub fn pasted(item: &ClipboardItem) -> Option<Pasted> {
    let files = item.entries.iter().find_map(|entry| match entry {
        ClipboardEntry::ExternalPaths(paths) => Some(paths.paths()),
        _ => None,
    });
    if let Some(files) = files {
        let any = files.iter().any(|path| !path.is_dir());
        return any.then(|| Pasted::Files(files.to_vec()));
    }
    // Copied from a page or a spreadsheet, there can be both.
    if item.text().is_some() {
        return None;
    }
    item.entries.iter().find_map(|entry| match entry {
        ClipboardEntry::Image(image) => Some(Pasted::Picture(image.bytes.clone())),
        _ => None,
    })
}

/// Gets the file at `path` ready to go with a message. A copy of a picture
/// goes in `dir`. Blocking.
///
/// # Errors
/// Why it can't be attached, for the human.
pub fn from_file(path: &Path, dir: &Path) -> Result<Attachment, String> {
    let name = file_name(path);
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    // It's saved, and sent, as text.
    if path.to_str().is_none() {
        return Err(format!(
            "“{name}” can't be attached: its name has characters Helm can't send."
        ));
    }
    let size = readable(&path, &name)?;
    let unreadable = |error| unreadable(&name, &error);
    let mut file = File::open(&path).map_err(unreadable)?;
    let mut head = Vec::new();
    file.by_ref()
        .take(32)
        .read_to_end(&mut head)
        .map_err(unreadable)?;
    let image = match Kind::of(&head, path.extension().and_then(|ext| ext.to_str())) {
        None => None,
        Some(_) if size > LARGEST_FILE => {
            return Err(format!(
                "“{name}” is {}. Images can be up to {}.",
                size_label(size),
                size_label(LARGEST_FILE)
            ));
        }
        Some(kind) => {
            let mut bytes = head;
            file.read_to_end(&mut bytes).map_err(unreadable)?;
            match kind {
                Kind::Known(format) => copy(&bytes, format, dir, &name)?,
                Kind::Heif => match heif_as_jpeg(&path, dir) {
                    Some(jpeg) => copy(&jpeg, ImageFormat::Jpeg, dir, &name)?,
                    None => None,
                },
            }
        }
    };
    Ok(Attachment {
        name,
        path,
        size,
        image,
    })
}

/// Gets a picture from the clipboard ready to go with a message, as a file
/// in `dir`. Blocking.
///
/// # Errors
/// Why it can't be attached, for the human.
pub fn from_clipboard(bytes: &[u8], dir: &Path) -> Result<Attachment, String> {
    if bytes.len() as u64 > LARGEST_FILE {
        return Err(format!(
            "The image you pasted is {}. Images can be up to {}.",
            size_label(bytes.len() as u64),
            size_label(LARGEST_FILE)
        ));
    }
    let copied = match Kind::of(bytes, None) {
        Some(Kind::Known(format)) => copy(bytes, format, dir, PASTED)?,
        _ => None,
    };
    let Some(image) = copied else {
        return Err("Helm can't read the image you pasted.".into());
    };
    Ok(Attachment {
        name: PASTED.into(),
        path: image.path.clone(),
        size: fs::metadata(&image.path).map_or(0, |metadata| metadata.len()),
        image: Some(image),
    })
}

/// Why `attachment` can't be sent now, for the human: it's gone, say.
pub fn problem(attachment: &Attachment) -> Option<String> {
    link(attachment).err()
}

/// What the agent gets of `attachments`, and why any can't go.
pub fn links(attachments: &[Attachment]) -> (Vec<FileLink>, Vec<String>) {
    let mut missing = Vec::new();
    let links = attachments
        .iter()
        .filter_map(|attachment| link(attachment).map_err(|why| missing.push(why)).ok())
        .collect();
    (links, missing)
}

fn link(attachment: &Attachment) -> Result<FileLink, String> {
    let name = &attachment.name;
    let image = match &attachment.image {
        Some(image) => {
            readable(&image.path, name)?;
            Some(ImageFile {
                path: image.path.clone(),
                mime_type: image.mime_type.clone(),
            })
        }
        None => None,
    };
    let path = place(attachment);
    Ok(FileLink {
        size: Some(readable(path, name)?),
        image,
        ..FileLink::new(path)
    })
}

/// Where the agent finds it: the file the human attached, or Helm's copy of
/// a picture that isn't there anymore.
pub fn place(attachment: &Attachment) -> &Path {
    match &attachment.image {
        Some(image) if !attachment.path.is_file() => &image.path,
        _ => &attachment.path,
    }
}

/// Removes Helm's copy of a picture that wasn't sent after all.
pub fn discard(attachment: &Attachment) {
    if let Some(image) = &attachment.image {
        let _ = fs::remove_file(&image.path);
        let _ = fs::remove_file(&image.thumbnail);
    }
}

/// A file's size, as "340 KB" or "1.2 MB".
pub fn size_label(bytes: u64) -> String {
    let in_units = |unit: u64| {
        let amount = bytes as f64 / unit as f64;
        if amount < 10. {
            format!("{amount:.1}").trim_end_matches(".0").to_string()
        } else {
            format!("{amount:.0}")
        }
    };
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{} KB", in_units(1_000)),
        1_000_000..1_000_000_000 => format!("{} MB", in_units(MB)),
        _ => format!("{} GB", in_units(1_000 * MB)),
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// How large the file at `path` is, if it's one Helm can read.
fn readable(path: &Path, name: &str) -> Result<u64, String> {
    let metadata = fs::metadata(path).map_err(|error| unreadable(name, &error))?;
    if metadata.is_dir() {
        return Err(format!(
            "“{name}” is a folder. Attach the files in it instead."
        ));
    }
    // Opening a pipe, say, could wait forever.
    if !metadata.is_file() {
        return Err(format!("“{name}” isn't a file Helm can attach."));
    }
    File::open(path).map_err(|error| unreadable(name, &error))?;
    Ok(metadata.len())
}

fn unreadable(name: &str, error: &io::Error) -> String {
    match error.kind() {
        ErrorKind::NotFound => format!("“{name}” isn't there anymore."),
        ErrorKind::PermissionDenied => format!("Helm isn't allowed to read “{name}”."),
        _ => format!("Helm couldn't read “{name}”: {error}."),
    }
}

/// A file that starts like a picture Helm can open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Known(ImageFormat),
    /// What iPhones take photos in, which macOS can turn into a JPEG.
    Heif,
}

impl Kind {
    /// By how it starts, since names can be wrong.
    fn of(head: &[u8], extension: Option<&str>) -> Option<Self> {
        const HEIF: [&[u8]; 7] = [
            b"heic", b"heix", b"heim", b"heis", b"mif1", b"msf1", b"avif",
        ];
        if cfg!(target_os = "macos")
            && head.get(4..8) == Some(b"ftyp")
            && head.get(8..12).is_some_and(|brand| HEIF.contains(&brand))
        {
            return Some(Kind::Heif);
        }
        let format = image::guess_format(head).ok()?;
        let known = match format {
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP => true,
            // So does any text that begins with "BM"; these four are zero.
            ImageFormat::Bmp => head.get(6..10) == Some(&[0; 4]),
            // So do cameras' raw files, with only a tiny preview to read.
            ImageFormat::Tiff => extension
                .is_none_or(|ext| ["tif", "tiff"].contains(&ext.to_ascii_lowercase().as_str())),
            _ => false,
        };
        known.then_some(Kind::Known(format))
    }
}

/// The photo at `path` as a JPEG, by macOS's own converter.
fn heif_as_jpeg(path: &Path, dir: &Path) -> Option<Vec<u8>> {
    fs::create_dir_all(dir).ok()?;
    let converted = dir.join(format!("converted-{}.jpg", unique_stamp()));
    let output = std::process::Command::new("/usr/bin/sips")
        .args(["-s", "format", "jpeg", "-s", "formatOptions", "best"])
        .arg(path)
        .arg("--out")
        .arg(&converted)
        .output();
    let jpeg = fs::read(&converted).ok();
    let _ = fs::remove_file(&converted);
    if jpeg.is_none() {
        tracing::info!(?output, "could not convert a photo; it goes as a file");
    }
    jpeg
}

/// Reads a picture and keeps a copy of it in `dir`: what agents get, and a
/// small one to show. `None` when it only looked like a picture: then it's a
/// file like any other.
fn copy(
    bytes: &[u8],
    format: ImageFormat,
    dir: &Path,
    name: &str,
) -> Result<Option<AttachedImage>, String> {
    let (image, plain) = match open(bytes, format) {
        Ok(Ok(opened)) => opened,
        Ok(Err((width, height))) => {
            return Err(format!(
                "“{name}” is {width} × {height} pixels, too large for Helm to open."
            ));
        }
        Err(error) => {
            tracing::info!(%error, ?format, "not a picture after all; it goes as a file");
            return Ok(None);
        }
    };
    let fits = image.width().max(image.height()) <= LONGEST_SIDE && bytes.len() <= LARGEST_COPY;
    // One with a camera's notes is written anew: they can say where it was
    // taken, and that it needs turning.
    let known = !matches!(format, ImageFormat::Bmp | ImageFormat::Tiff);
    let original = (fits && plain && known).then_some(bytes);
    save(image, original, format, dir)
        .map(Some)
        .map_err(|error| format!("Helm couldn't keep a copy of “{name}”: {error}."))
}

/// A picture, and whether its file has nothing else in it.
type Opened = (DynamicImage, bool);

/// The picture, upright; or its size, when that's more than Helm opens.
fn open(bytes: &[u8], format: ImageFormat) -> image::ImageResult<Result<Opened, (u32, u32)>> {
    let mut decoder = ImageReader::with_format(Cursor::new(bytes), format).into_decoder()?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MOST_PIXELS {
        return Ok(Err((width, height)));
    }
    let turned = decoder.orientation()?;
    let plain = decoder.exif_metadata()?.is_none();
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(turned);
    Ok(Ok((image, plain)))
}

/// Saves the two copies of `image`. The one for agents is `original`, the
/// file as it was, when that's something they take.
fn save(
    mut image: DynamicImage,
    original: Option<&[u8]>,
    format: ImageFormat,
    dir: &Path,
) -> image::ImageResult<AttachedImage> {
    // A photo has more detail than a PNG should hold.
    let photo = format == ImageFormat::Jpeg;
    let longest = |image: &DynamicImage| image.width().max(image.height());
    if longest(&image) > LONGEST_SIDE {
        image = image.resize(LONGEST_SIDE, LONGEST_SIDE, FilterType::CatmullRom);
    }
    let (bytes, format) = match original {
        Some(bytes) => (bytes.to_vec(), format),
        None => encode(&image, photo, LARGEST_COPY)?,
    };
    let (width, height) = (image.width(), image.height());
    if longest(&image) > THUMBNAIL_SIDE {
        image = image.thumbnail(THUMBNAIL_SIDE, THUMBNAIL_SIDE);
    }
    let (thumbnail, thumbnail_format) = encode(&image, photo, LARGEST_COPY)?;

    fs::create_dir_all(dir)?;
    let stamp = unique_stamp();
    let file = |suffix: &str, format: ImageFormat| {
        let extension = format.extensions_str()[0];
        dir.join(format!("image-{stamp}{suffix}.{extension}"))
    };
    let attached = AttachedImage {
        path: file("", format),
        mime_type: format.to_mime_type().into(),
        width,
        height,
        thumbnail: file("-small", thumbnail_format),
    };
    fs::write(&attached.path, bytes)?;
    fs::write(&attached.thumbnail, thumbnail)?;
    Ok(attached)
}

/// `image` as a PNG, or as a JPEG for a photo or when a PNG is over `most`
/// bytes.
fn encode(
    image: &DynamicImage,
    photo: bool,
    most: usize,
) -> image::ImageResult<(Vec<u8>, ImageFormat)> {
    if !photo {
        let mut png = Vec::new();
        // Eight bits a channel: models don't see more.
        let plain = if image.color().has_alpha() {
            DynamicImage::from(image.to_rgba8())
        } else {
            DynamicImage::from(image.to_rgb8())
        };
        plain.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)?;
        if png.len() <= most {
            return Ok((png, ImageFormat::Png));
        }
    }
    let opaque = on_white(image);
    let mut jpeg = Vec::new();
    for quality in [88, 70, 50] {
        jpeg.clear();
        JpegEncoder::new_with_quality(&mut jpeg, quality).encode_image(&opaque)?;
        if jpeg.len() <= most {
            break;
        }
    }
    Ok((jpeg, ImageFormat::Jpeg))
}

/// `image` without its transparency, which a JPEG can't have.
fn on_white(image: &DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let image = image.to_rgba8();
    RgbImage::from_fn(image.width(), image.height(), |x, y| {
        let [r, g, b, alpha] = image.get_pixel(x, y).0;
        let over = |channel: u8| {
            let (channel, alpha) = (u32::from(channel), u32::from(alpha));
            ((channel * alpha + 255 * (255 - alpha)) / 255) as u8
        };
        Rgb([over(r), over(g), over(b)])
    })
}

#[cfg(test)]
mod tests {
    use gpui_kit::{ClipboardString, ExternalPaths, Image};
    use image::codecs::png::PngEncoder;
    use image::{ImageEncoder as _, Rgba, RgbaImage};

    use super::*;

    /// A place with some files, and Helm's folder for their copies.
    struct Place {
        root: tempfile::TempDir,
    }

    impl Place {
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().unwrap(),
            }
        }

        fn copies(&self) -> PathBuf {
            self.root.path().join("copies")
        }

        fn file(&self, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
            let path = self.root.path().join(name);
            fs::write(&path, contents).unwrap();
            path
        }

        fn attach(&self, path: &Path) -> Result<Attachment, String> {
            from_file(path, &self.copies())
        }
    }

    fn encoded(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), format)
            .unwrap();
        bytes
    }

    /// Red on the left, blue on the right.
    fn two_sides(width: u32, height: u32) -> DynamicImage {
        RgbImage::from_fn(width, height, |x, _| {
            Rgb(if x < width / 2 {
                [220, 20, 20]
            } else {
                [20, 20, 220]
            })
        })
        .into()
    }

    #[test]
    fn a_picture_that_fits_goes_as_it_is() {
        let place = Place::new();
        let png = encoded(&two_sides(40, 30), ImageFormat::Png);
        // Told by what's in it, not by its name.
        let attached = place.attach(&place.file("shot.txt", &png)).unwrap();
        assert_eq!(attached.name, "shot.txt");
        assert_eq!(attached.size, png.len() as u64);
        let image = attached.image.unwrap();
        assert_eq!((image.width, image.height), (40, 30));
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(fs::read(&image.path).unwrap(), png);
        assert!(image.path.starts_with(place.copies()));
        assert!(image::open(&image.thumbnail).is_ok());
    }

    #[test]
    fn a_large_picture_is_scaled_down() {
        let place = Place::new();
        let path = place.file("wide.png", encoded(&two_sides(3000, 600), ImageFormat::Png));
        let image = place.attach(&path).unwrap().image.unwrap();
        assert_eq!((image.width, image.height), (2000, 400));
        let copy = image::open(&image.path).unwrap();
        assert_eq!((copy.width(), copy.height()), (2000, 400));
        let small = image::open(&image.thumbnail).unwrap();
        assert_eq!((small.width(), small.height()), (640, 128));
    }

    #[test]
    fn a_picture_agents_do_not_know_is_converted() {
        let place = Place::new();
        for (name, format) in [("a.bmp", ImageFormat::Bmp), ("a.tiff", ImageFormat::Tiff)] {
            let path = place.file(name, encoded(&two_sides(8, 8), format));
            let image = place.attach(&path).unwrap().image.unwrap();
            assert_eq!(image.mime_type, "image/png", "{name}");
            assert!(image::open(&image.path).is_ok());
        }
    }

    #[test]
    fn a_photo_is_upright_and_does_not_say_where_it_was_taken() {
        // A camera's notes: one entry, orientation 6, a quarter turn
        // clockwise. What follows stands in for the place.
        let mut notes = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
        notes.extend(b"52.3702N 4.8952E");
        let place = Place::new();
        let taken = two_sides(80, 40);
        let (mut jpeg, mut png) = (Vec::new(), Vec::new());
        let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, 90);
        encoder.set_exif_metadata(notes.clone()).unwrap();
        encoder.encode_image(&taken).unwrap();
        let mut encoder = PngEncoder::new(&mut png);
        encoder.set_exif_metadata(notes).unwrap();
        taken.write_with_encoder(encoder).unwrap();

        for (name, photo) in [("IMG_1.jpg", jpeg), ("IMG_1.png", png)] {
            let noted = |bytes: &[u8]| bytes.windows(8).any(|bytes| bytes == b"52.3702N");
            assert!(noted(&photo), "{name}");
            let image = place
                .attach(&place.file(name, photo))
                .unwrap()
                .image
                .unwrap();
            assert_eq!((image.width, image.height), (40, 80), "{name} is turned");
            for path in [&image.path, &image.thumbnail] {
                let copy = fs::read(path).unwrap();
                assert!(!noted(&copy), "{name}");
                // What was on the left is on top.
                let pixels = image::load_from_memory(&copy).unwrap().to_rgb8();
                let (top, bottom) = (pixels.get_pixel(20, 10), pixels.get_pixel(20, 70));
                assert!(top[0] > 150 && bottom[2] > 150, "{top:?} over {bottom:?}");
            }
        }
    }

    /// Photos from an iPhone, which only macOS itself can read.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_heic_photo_is_converted() {
        let place = Place::new();
        let png = place.file("a.png", encoded(&two_sides(64, 48), ImageFormat::Png));
        let heic = place.root.path().join("IMG_2.HEIC");
        let made = std::process::Command::new("/usr/bin/sips")
            .args(["-s", "format", "heic"])
            .arg(&png)
            .arg("--out")
            .arg(&heic)
            .output();
        if !heic.is_file() {
            eprintln!("skipped: this Mac can't make a HEIC photo ({made:?})");
            return;
        }
        let attached = place.attach(&heic).unwrap();
        let image = attached.image.expect("a picture");
        assert_eq!(attached.path, heic);
        assert_eq!(image.mime_type, "image/jpeg");
        assert_eq!((image.width, image.height), (64, 48));
        let kept = fs::read_dir(place.copies()).unwrap().count();
        assert_eq!(kept, 2, "the copy and the small one, nothing in between");
    }

    #[test]
    fn a_noisy_picture_still_fits() {
        // Noise doesn't compress: as a PNG this is well over the limit.
        let mut seed = 1_u32;
        let noise = RgbaImage::from_fn(1400, 1400, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [r, g, b, _] = seed.to_be_bytes();
            Rgba([r, g, b, 255])
        });
        let place = Place::new();
        let path = place.file("noise.png", encoded(&noise.into(), ImageFormat::Png));
        assert!(fs::metadata(&path).unwrap().len() > LARGEST_COPY as u64);
        let image = place.attach(&path).unwrap().image.unwrap();
        assert_eq!(image.mime_type, "image/jpeg");
        assert!(fs::metadata(&image.path).unwrap().len() <= LARGEST_COPY as u64);
    }

    #[test]
    fn transparency_turns_white_in_a_jpeg() {
        let clear = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 0]));
        assert_eq!(on_white(&clear.into()).get_pixel(0, 0).0, [255; 3]);
        let half = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 128]));
        assert_eq!(on_white(&half.into()).get_pixel(0, 0).0, [127; 3]);
    }

    #[test]
    fn other_files_stay_where_they_are() {
        let place = Place::new();
        for (name, contents) in [
            ("notes.md", &b"# Notes"[..]),
            // Starts like a PNG, and isn't one: maybe that's the question.
            ("broken.png", b"\x89PNG\r\n\x1a\nbroken"),
            // Starts like a bitmap.
            ("cars.txt", b"BMW, Volvo"),
            ("empty", b""),
            // A camera's raw file starts like a TIFF.
            ("IMG_3.CR2", b"II*\0\x10\0\0\0CR\x02\0"),
            ("logo.svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
        ] {
            let path = place.file(name, contents);
            let attached = place.attach(&path).unwrap();
            assert_eq!(attached.image, None, "{name}");
            assert_eq!(attached.path, path);
            let (links, missing) = links(std::slice::from_ref(&attached));
            assert!(missing.is_empty());
            assert_eq!(links[0].path, path);
            assert_eq!(links[0].size, Some(contents.len() as u64));
            assert_eq!(links[0].image, None);
        }
    }

    #[test]
    fn what_cannot_be_attached_says_why() {
        let place = Place::new();
        let why = |path: &Path| place.attach(path).unwrap_err();
        let gone = place.root.path().join("gone.pdf");
        assert_eq!(why(&gone), "“gone.pdf” isn't there anymore.");
        let folder = place.root.path().join("src");
        fs::create_dir(&folder).unwrap();
        assert!(why(&folder).starts_with("“src” is a folder."));

        // Only its start and size matter: no need to write 60 MB.
        let huge = place.file("huge.png", encoded(&two_sides(4, 4), ImageFormat::Png));
        let file = File::options().write(true).open(&huge).unwrap();
        file.set_len(62 * MB).unwrap();
        assert_eq!(
            why(&huge),
            "“huge.png” is 62 MB. Images can be up to 50 MB."
        );
        assert!(!place.copies().exists(), "nothing was kept");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let locked = place.file("locked.txt", "x");
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
            // Root reads it all the same.
            if File::open(&locked).is_err() {
                assert_eq!(why(&locked), "Helm isn't allowed to read “locked.txt”.");
            }
        }
    }

    #[test]
    fn a_file_that_goes_missing_is_not_sent() {
        let place = Place::new();
        let notes = place.attach(&place.file("notes.md", "x")).unwrap();
        let png = encoded(&two_sides(4, 4), ImageFormat::Png);
        let shot = place.attach(&place.file("shot.png", png)).unwrap();
        assert_eq!(problem(&notes), None);
        assert_eq!(links(std::slice::from_ref(&shot)).0[0].path, shot.path);

        fs::remove_file(&notes.path).unwrap();
        fs::remove_file(&shot.path).unwrap();
        assert_eq!(
            problem(&notes).as_deref(),
            Some("“notes.md” isn't there anymore.")
        );
        // Helm still has the picture.
        let copy = shot.image.clone().unwrap();
        let (links, missing) = links(&[notes, shot.clone()]);
        assert_eq!(missing, ["“notes.md” isn't there anymore."]);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].path, copy.path);
        assert_eq!(links[0].image.as_ref().unwrap().path, copy.path);

        discard(&shot);
        assert!(problem(&shot).is_some());
        assert_eq!(fs::read_dir(place.copies()).unwrap().count(), 0);
    }

    #[test]
    fn a_pasted_picture_becomes_a_file() {
        let place = Place::new();
        let png = encoded(&two_sides(12, 8), ImageFormat::Png);
        let attached = from_clipboard(&png, &place.copies()).unwrap();
        assert_eq!(attached.name, "Pasted image");
        assert_eq!(attached.size, png.len() as u64);
        assert_eq!(attached.image.unwrap().path, attached.path);
        assert!(from_clipboard(b"not a picture", &place.copies()).is_err());
    }

    #[test]
    fn pasting_text_is_left_to_the_text_box() {
        let place = Place::new();
        let text = || ClipboardEntry::String(ClipboardString::new("a.txt".into()));
        let picture =
            || ClipboardEntry::Image(Image::from_bytes(gpui_kit::ImageFormat::Png, vec![1, 2, 3]));
        let paths = |paths: &[&Path]| {
            let paths = paths.iter().map(|path| path.to_path_buf()).collect();
            ClipboardEntry::ExternalPaths(ExternalPaths(paths))
        };
        let paste = |entries: Vec<ClipboardEntry>| pasted(&ClipboardItem { entries });

        assert_eq!(paste(vec![text()]), None);
        assert_eq!(paste(vec![text(), picture()]), None, "cells of a table");
        assert_eq!(paste(vec![picture()]), Some(Pasted::Picture(vec![1, 2, 3])));
        // The Finder adds a copied file's name as text.
        let file = place.file("a.txt", "x");
        assert_eq!(
            paste(vec![paths(&[&file]), text()]),
            Some(Pasted::Files(vec![file.clone()]))
        );
        let folder = place.root.path();
        assert_eq!(paste(vec![paths(&[folder]), text()]), None);
        assert_eq!(
            paste(vec![paths(&[folder, &file])]),
            Some(Pasted::Files(vec![folder.into(), file])),
            "it says why it leaves the folder"
        );
        assert_eq!(paste(Vec::new()), None);
    }

    #[test]
    fn sizes_are_short() {
        let labels = [
            0,
            999,
            1_000,
            1_240,
            340_400,
            1_200_000,
            62 * MB,
            5_300 * MB,
        ]
        .map(size_label);
        assert_eq!(
            labels,
            [
                "0 bytes",
                "999 bytes",
                "1 KB",
                "1.2 KB",
                "340 KB",
                "1.2 MB",
                "62 MB",
                "5.3 GB"
            ]
        );
    }
}
