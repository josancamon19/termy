//! Pictures as PNG files.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::dictionary::CFDictionaryRef;
use core_foundation::string::{CFString, CFStringRef};
use core_foundation::url::{CFURL, CFURLRef};
use core_graphics::base::{
    kCGBitmapByteOrder32Little, kCGImageAlphaNoneSkipFirst, kCGImageAlphaPremultipliedFirst,
    kCGRenderingIntentDefault,
};
use core_graphics::color_space::{CGColorSpace, kCGColorSpaceSRGB};
use core_graphics::context::CGContext;
use core_graphics::data_provider::CGDataProvider;
use core_graphics::geometry::{CGPoint, CGRect, CGSize};
use core_graphics::image::CGImage;
use foreign_types::ForeignType;

use super::metal::Image;

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageDestinationCreateWithURL(
        url: CFURLRef,
        kind: CFStringRef,
        count: usize,
        options: CFDictionaryRef,
    ) -> CFTypeRef;
    fn CGImageDestinationAddImage(
        destination: CFTypeRef,
        image: *mut core_graphics::sys::CGImage,
        properties: CFDictionaryRef,
    );
    fn CGImageDestinationFinalize(destination: CFTypeRef) -> bool;
    fn CGImageSourceCreateWithURL(url: CFURLRef, options: CFDictionaryRef) -> CFTypeRef;
    fn CGImageSourceCreateImageAtIndex(
        source: CFTypeRef,
        index: usize,
        options: CFDictionaryRef,
    ) -> *mut core_graphics::sys::CGImage;
}

/// The pixels of the picture in a PNG file, as ImageIO reads it: see [`pixels_of`].
pub fn read_png(path: &Path) -> io::Result<Image> {
    let missing = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("no picture in {}", path.display()),
        )
    };
    let url = CFURL::from_path(path, false).ok_or_else(missing)?;
    // SAFETY: both functions take the objects they are given here, and null for "no
    // options"; what they give is ours to release, or null.
    let picture = unsafe {
        let source = CGImageSourceCreateWithURL(url.as_concrete_TypeRef(), std::ptr::null());
        if source.is_null() {
            return Err(missing());
        }
        let source = CFType::wrap_under_create_rule(source);
        let picture = CGImageSourceCreateImageAtIndex(source.as_CFTypeRef(), 0, std::ptr::null());
        if picture.is_null() {
            return Err(missing());
        }
        CGImage::from_ptr(picture)
    };
    Ok(pixels_of(&picture))
}

/// The pixels of a picture, in blue, green, red and alpha bytes of sRGB: a picture in
/// another color space (a screen's) is converted, so that it can be compared with what
/// the renderer draws.
pub fn pixels_of(picture: &CGImage) -> Image {
    let (width, height) = (picture.width(), picture.height());
    // SAFETY: the name of the color space is a constant of CoreGraphics.
    let space =
        CGColorSpace::create_with_name(unsafe { kCGColorSpaceSRGB }).expect("the sRGB color space");
    let layout = kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little;
    let mut context =
        CGContext::create_bitmap_context(None, width, height, 8, width * 4, &space, layout);
    let all = CGRect::new(
        &CGPoint::new(0.0, 0.0),
        &CGSize::new(width as f64, height as f64),
    );
    context.draw_image(all, picture);
    let mut bgra = context.data().to_vec();
    // A context may pad its rows; the picture has none.
    let row = context.bytes_per_row();
    if row != width * 4 {
        bgra = bgra
            .chunks(row)
            .flat_map(|line| line[..width * 4].to_vec())
            .collect();
    }
    Image {
        width: width as u32,
        height: height as u32,
        bgra,
    }
}

/// Writes `image` as a PNG file at `path`, in place of what is there. The fourth
/// byte of a pixel is left out: the picture has no transparency.
///
/// The file is written under another name next to `path` first and then given its
/// name, so that nobody reads half a file.
pub fn write_png(image: &Image, path: &Path) -> io::Result<()> {
    let (width, height) = (image.width as usize, image.height as usize);
    let bytes = width.checked_mul(height).and_then(|n| n.checked_mul(4));
    if width == 0 || height == 0 || bytes != Some(image.bgra.len()) {
        let found = image.bgra.len();
        let why = format!("{found} bytes are no picture of {width} by {height} pixels");
        return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".tmp-{}", std::process::id()));
    let temporary = PathBuf::from(temporary);
    // Made here first: when no file can be written there, the system says why,
    // which ImageIO does not. And made new: a name that is taken, be it by a link
    // somebody left there, is an error and not a file to write over.
    let mut new = std::fs::OpenOptions::new();
    new.write(true).create_new(true).open(&temporary)?;
    let written = encode(image, &temporary).and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Has ImageIO write the picture to `path`. The picture has the bytes its size
/// says: [`write_png`] saw to that.
fn encode(image: &Image, path: &Path) -> io::Result<()> {
    let failed = || io::Error::other("the picture could not be written as a PNG file");
    // SAFETY: the name of the color space is a constant of CoreGraphics.
    let space = CGColorSpace::create_with_name(unsafe { kCGColorSpaceSRGB }).ok_or_else(failed)?;
    let (width, height) = (image.width as usize, image.height as usize);
    let pixels = CGDataProvider::from_buffer(Arc::new(image.bgra.clone()));
    // Blue, green and red, and a fourth byte that says nothing.
    let layout = kCGBitmapByteOrder32Little | kCGImageAlphaNoneSkipFirst;
    let intent = kCGRenderingIntentDefault;
    let picture = CGImage::new(
        width,
        height,
        8,
        32,
        width * 4,
        &space,
        layout,
        &pixels,
        false,
        intent,
    );
    let url = CFURL::from_path(path, false).ok_or_else(failed)?;
    let kind = CFString::from_static_string("public.png");
    // SAFETY: the functions take the objects they are given here, which are alive,
    // and null for "no options". What the first gives is ours to release, or null.
    unsafe {
        let destination = CGImageDestinationCreateWithURL(
            url.as_concrete_TypeRef(),
            kind.as_concrete_TypeRef(),
            1,
            std::ptr::null(),
        );
        if destination.is_null() {
            return Err(failed());
        }
        let destination = CFType::wrap_under_create_rule(destination);
        CGImageDestinationAddImage(
            destination.as_CFTypeRef(),
            picture.as_ptr(),
            std::ptr::null(),
        );
        if !CGImageDestinationFinalize(destination.as_CFTypeRef()) {
            return Err(failed());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// An empty folder of one test's own, gone again when the test is over, however it
    /// ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let name = format!("termy-test-{}-{name}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl std::ops::Deref for Scratch {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_written_file_reads_back_as_the_same_pixels() {
        let dir = Scratch::new("png-round-trip");
        #[rustfmt::skip]
        let image = Image { width: 3, height: 2, bgra: vec![
            0, 0, 255, 255,  0, 255, 0, 255,  255, 0, 0, 255,
            18, 17, 15, 255,  222, 217, 214, 255,  0, 0, 0, 255] };
        let path = dir.join("out.png");
        write_png(&image, &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(
            (&bytes[16..20], &bytes[20..24]),
            (&[0, 0, 0, 3][..], &[0, 0, 0, 2][..])
        );
        let back = read_png(&path).unwrap();
        assert_eq!((back.width, back.height), (3, 2));
        let close = |(a, b): (&u8, &u8)| a.abs_diff(*b) <= 1;
        assert!(
            back.bgra.iter().zip(&image.bgra).all(close),
            "{:?}",
            back.bgra
        );
        assert_eq!(files(&dir), ["out.png"], "no temporary file is left");
    }

    #[test]
    fn the_fourth_byte_of_a_pixel_is_not_transparency() {
        let dir = Scratch::new("png-opaque");
        let image = Image {
            width: 2,
            height: 1,
            bgra: vec![18, 17, 15, 0, 200, 100, 50, 7],
        };
        let path = dir.join("out.png");
        write_png(&image, &path).unwrap();
        let back = read_png(&path).unwrap();
        assert_eq!(back.bgra, [18, 17, 15, 255, 200, 100, 50, 255]);
    }

    #[test]
    fn writing_again_replaces_the_file() {
        let dir = Scratch::new("png-twice");
        let path = dir.join("out.png");
        let picture = |blue: u8| Image {
            width: 1,
            height: 1,
            bgra: vec![blue, 0, 0, 255],
        };
        write_png(&picture(10), &path).unwrap();
        write_png(&picture(250), &path).unwrap();
        assert_eq!(read_png(&path).unwrap().bgra, [250, 0, 0, 255]);
        assert_eq!(files(&dir), ["out.png"]);
    }

    #[test]
    fn a_file_that_cannot_be_written_is_an_error() {
        let image = Image {
            width: 1,
            height: 1,
            bgra: vec![0, 0, 0, 255],
        };
        // The system's own word for it.
        let error = write_png(&image, Path::new("/nonexistent-dir-for-termy/out.png"));
        assert_eq!(error.unwrap_err().kind(), io::ErrorKind::NotFound);
        let dir = Scratch::new("png-empty");
        let nothing = Image {
            width: 0,
            height: 0,
            bgra: vec![],
        };
        assert!(write_png(&nothing, &dir.join("out.png")).is_err());
        assert_eq!(files(&dir), [""; 0]);
    }

    #[test]
    fn a_name_taken_where_the_file_is_written_first_is_an_error_and_no_link_is_followed() {
        let dir = Scratch::new("png-taken");
        let image = Image {
            width: 1,
            height: 1,
            bgra: vec![0, 0, 0, 255],
        };
        let path = dir.join("out.png");
        // A link under the name the file is written under first, as somebody else
        // who can write to the folder could leave one, to a file that is not theirs.
        let other = dir.join("somebody-elses");
        std::fs::write(&other, b"not a picture").unwrap();
        let first = dir.join(format!("out.png.tmp-{}", std::process::id()));
        std::os::unix::fs::symlink(&other, &first).unwrap();
        let error = write_png(&image, &path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&other).unwrap(), b"not a picture");
        let link = std::fs::symlink_metadata(&first).unwrap();
        assert!(link.file_type().is_symlink(), "the link is left alone");
        assert!(!path.exists());
    }

    #[test]
    fn the_encoder_says_when_it_wrote_nothing() {
        // What `write_png` rules out before it comes to this: a folder that is not
        // there. ImageIO itself has no more to say about it than "no".
        let image = Image {
            width: 1,
            height: 1,
            bgra: vec![0, 0, 0, 255],
        };
        let error = encode(&image, Path::new("/nonexistent-dir-for-termy/out.png")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(
            error.to_string().contains("could not be written"),
            "{error}"
        );
        // Nor about a name that a folder has.
        let dir = Scratch::new("png-encoder");
        let taken = dir.join("taken");
        std::fs::create_dir(&taken).unwrap();
        let error = encode(&image, &taken).unwrap_err();
        assert!(
            error.to_string().contains("could not be written"),
            "{error}"
        );
        assert!(taken.is_dir());
        // Nor about a folder that takes no new files.
        use std::os::unix::fs::PermissionsExt;
        let locked = dir.join("locked");
        std::fs::create_dir(&locked).unwrap();
        let inside = locked.join("out.png");
        std::fs::write(&inside, b"as it was").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = encode(&image, &inside);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = result.unwrap_err();
        assert!(
            error.to_string().contains("could not be written"),
            "{error}"
        );
        assert_eq!(std::fs::read(&inside).unwrap(), b"as it was");
    }

    #[test]
    fn a_picture_with_the_wrong_number_of_bytes_is_refused() {
        let dir = Scratch::new("png-bytes");
        for bytes in [0, 15, 17] {
            let image = Image {
                width: 2,
                height: 2,
                bgra: vec![255; bytes],
            };
            let error = write_png(&image, &dir.join("out.png")).unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::InvalidInput,
                "{bytes}: {error}"
            );
        }
        assert_eq!(files(&dir), [""; 0]);
    }

    #[test]
    fn a_path_that_is_a_folder_is_an_error_and_leaves_nothing_behind() {
        let dir = Scratch::new("png-folder");
        let folder = dir.join("taken");
        std::fs::create_dir(&folder).unwrap();
        let image = Image {
            width: 1,
            height: 1,
            bgra: vec![0, 0, 0, 255],
        };
        assert!(write_png(&image, &folder).is_err());
        assert_eq!(files(&dir), ["taken"], "the temporary file is gone again");
        assert!(folder.is_dir());
    }
}
