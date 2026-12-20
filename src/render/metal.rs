//! Drawing frames with Metal.
//!
//! A [`Gpu`] holds what is made once (the pipelines), what changes now and then
//! (the two atlas textures) and what changes with every frame (the buffers the
//! lists of a [`Frame`] are copied into). [`Gpu::encode`] gives the commands that
//! draw a frame into a texture; [`Gpu::render`] runs them into a texture of its
//! own and reads the picture back.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlendFactor, MTLBuffer, MTLClearColor, MTLCommandBuffer, MTLCommandBufferStatus,
    MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary,
    MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRegion, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLResource,
    MTLResourceOptions, MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use super::frame::{Frame, Quad, Rect};
use super::glyphs::Upload;
use crate::config::Rgb;

/// A texture of the GPU's.
pub type Texture = ProtocolObject<dyn MTLTexture>;
/// Commands for the GPU.
pub type CommandBuffer = ProtocolObject<dyn MTLCommandBuffer>;
/// A GPU.
pub type Device = ProtocolObject<dyn MTLDevice>;
type Buffer = ProtocolObject<dyn MTLBuffer>;
type Pipeline = ProtocolObject<dyn MTLRenderPipelineState>;

/// How wide and high the largest texture is.
const MAX_TEXTURE: u32 = 16_384;
/// About how many bytes of nothing a new atlas is filled with at a time.
const ZEROS: usize = 1 << 20;

/// What the shaders read as it is in memory.
///
/// # Safety
///
/// The type is `#[repr(C)]`, the shaders declare the same fields, and every byte of
/// it belongs to a field.
unsafe trait Instance: Copy {}
// SAFETY: four numbers of 16 bits and four bytes are 12 bytes with nothing between
// them: `Rect` in shaders.metal.
unsafe impl Instance for Rect {}
// SAFETY: six numbers of 16 bits, four bytes and a number of 32 bits are 20 bytes
// with nothing between them: `Quad` in shaders.metal.
unsafe impl Instance for Quad {}
const _: () = assert!(size_of::<Rect>() == 12 && size_of::<Quad>() == 20);

#[cfg(termy_metallib)]
fn compiled_library(device: &Device) -> Result<Retained<ProtocolObject<dyn MTLLibrary>>, String> {
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSError;
    unsafe extern "C" {
        fn dispatch_data_create(
            bytes: *const u8,
            len: usize,
            queue: *mut c_void,
            destructor: *mut c_void,
        ) -> *mut AnyObject;
        fn dispatch_release(data: *mut AnyObject);
    }
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/termy.metallib"));
    // SAFETY: the default destructor copies the provided bytes. Metal expects
    // a dispatch_data_t, an Objective-C object on macOS. Release our reference
    // after this synchronous call, including on library loading errors.
    unsafe {
        let data = dispatch_data_create(
            bytes.as_ptr(),
            bytes.len(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let data = NonNull::new(data).ok_or("cannot allocate shader data")?;
        let library: Result<Retained<ProtocolObject<dyn MTLLibrary>>, Retained<NSError>> =
            objc2::msg_send_id![device, newLibraryWithData: data.as_ref(), error: _];
        dispatch_release(data.as_ptr());
        library.map_err(|e| e.localizedDescription().to_string())
    }
}

/// A picture read back from the GPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    /// Row after row from the top: blue, green, red and alpha of each pixel. Alpha
    /// is 255.
    pub bgra: Vec<u8>,
}

impl Image {
    /// The color `x` pixels from the left and `y` from the top.
    ///
    /// # Panics
    ///
    /// When the picture has no such pixel.
    pub fn pixel(&self, x: u32, y: u32) -> Rgb {
        assert!(
            x < self.width && y < self.height,
            "pixel {x},{y} of {} by {}",
            self.width,
            self.height
        );
        let at = (y as usize * self.width as usize + x as usize) * 4;
        Rgb::new(self.bgra[at + 2], self.bgra[at + 1], self.bgra[at])
    }
}

/// A texture of glyph pictures.
struct Atlas {
    texture: Retained<Texture>,
    /// How many texels wide and high it is.
    size: u32,
}

impl Atlas {
    /// An atlas of `size` by `size` texels with nothing in it: masks, or with
    /// `color` pictures in colors.
    fn new(device: &Device, color: bool, size: u32) -> Option<Atlas> {
        let (format, bytes) = match color {
            true => (MTLPixelFormat::BGRA8Unorm, 4),
            false => (MTLPixelFormat::R8Unorm, 1),
        };
        let texture = texture(device, format, (size, size), MTLTextureUsage::ShaderRead)?;
        // Nothing says what a new texture holds: fill it with nothing. (This Mac's
        // GPU hands out empty ones, so no test can tell.)
        let (side, row) = (size as usize, size as usize * bytes);
        // The first strip is the largest.
        let zeros = vec![0u8; strips(side, row).next().map_or(0, |(_, rows)| rows * row)];
        for (y, rows) in strips(side, row) {
            // SAFETY: the strip is rows of the texture, and `zeros` holds `row`
            // bytes for each row of the largest strip.
            unsafe {
                texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                    region(0, y, side, rows),
                    0,
                    NonNull::from(zeros.as_slice()).cast(),
                    row,
                );
            }
        }
        Some(Atlas { texture, size })
    }
}

#[derive(Default)]
struct InFlight {
    lists: [Option<Retained<Buffer>>; 3],
    commands: Option<Retained<CommandBuffer>>,
}

/// What draws frames with this Mac's GPU. It is used from one thread at a time.
pub struct Gpu {
    device: Retained<Device>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    rects: Retained<Pipeline>,
    glyphs: Retained<Pipeline>,
    /// Where the glyph pictures are: the masks, and the pictures in colors.
    atlases: [Atlas; 2],
    /// The lists of the frame drawn last, as the shaders read them: under, glyphs,
    /// over.
    lists: [Option<Retained<Buffer>>; 3],
    /// The commands that read the lists and the atlases as they are now.
    last: Option<Retained<CommandBuffer>>,
    /// Two older submissions can still be reading their own lists.
    pending: [InFlight; 2],
    next: usize,
}

impl Gpu {
    /// `Err` says in a sentence why nothing can be drawn: the Mac has no GPU for
    /// Metal, or the shaders are not right.
    pub fn new() -> Result<Gpu, String> {
        #[cfg(termy_metallib)]
        if let Ok(gpu) = Self::with_shaders("") {
            return Ok(gpu);
        }
        Self::with_shaders(include_str!("shaders.metal"))
    }

    fn with_shaders(source: &str) -> Result<Gpu, String> {
        autoreleasepool(|_| {
            // SAFETY: the function takes nothing, and gives an object that is ours
            // to release, or null.
            let device = unsafe { Retained::from_raw(MTLCreateSystemDefaultDevice()) }
                .ok_or("this Mac has no GPU that draws with Metal")?;
            let queue = device
                .newCommandQueue()
                .ok_or("the GPU takes no commands")?;
            let library = match source {
                #[cfg(termy_metallib)]
                "" => compiled_library(&device)?,
                _ => device
                    .newLibraryWithSource_options_error(&NSString::from_str(source), None)
                    .map_err(|error| {
                        format!(
                            "the shaders do not compile: {}",
                            error.localizedDescription()
                        )
                    })?,
            };
            let pipeline = |vertex: &str, fragment: &str| -> Result<Retained<Pipeline>, String> {
                let function = |name: &str| {
                    library
                        .newFunctionWithName(&NSString::from_str(name))
                        .ok_or_else(|| format!("the shaders have no function {name}"))
                };
                let descriptor = MTLRenderPipelineDescriptor::new();
                let (vertex, fragment) = (function(vertex)?, function(fragment)?);
                descriptor.setVertexFunction(Some(&vertex));
                descriptor.setFragmentFunction(Some(&fragment));
                // SAFETY: a pipeline has a color attachment 0.
                let attachment =
                    unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
                attachment.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                // Colors arrive multiplied by their alpha.
                attachment.setBlendingEnabled(true);
                attachment.setSourceRGBBlendFactor(MTLBlendFactor::One);
                attachment.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                attachment.setSourceAlphaBlendFactor(MTLBlendFactor::One);
                attachment.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                device
                    .newRenderPipelineStateWithDescriptor_error(&descriptor)
                    .map_err(|error| {
                        let why = error.localizedDescription();
                        format!("the GPU does not take the shaders: {why}")
                    })
            };
            let rects = pipeline("vs_rect", "fs_rect")?;
            let glyphs = pipeline("vs_glyph", "fs_glyph")?;
            // Until the first upload, one empty texel stands in for each atlas.
            let stand_in =
                |color: bool| Atlas::new(&device, color, 1).ok_or("the GPU gives no texture");
            let atlases = [stand_in(false)?, stand_in(true)?];
            Ok(Gpu {
                device,
                queue,
                rects,
                glyphs,
                atlases,
                lists: [None, None, None],
                last: None,
                pending: Default::default(),
                next: 0,
            })
        })
    }

    /// Takes the sizes of the mask atlas and of the color atlas, and pictures to
    /// put into them. An atlas whose size is new is a new one, with nothing in it:
    /// its old pictures are gone. A picture that does not fit its atlas, or has
    /// not the bytes its size asks for, is left out.
    pub fn upload(&mut self, atlas_sizes: (u32, u32), uploads: &[Upload]) {
        autoreleasepool(|_| {
            for (index, size) in [atlas_sizes.0, atlas_sizes.1].into_iter().enumerate() {
                if self.atlases[index].size != size {
                    // A size no texture has leaves the atlas as it is: nothing
                    // is read or written outside it.
                    if let Some(atlas) = Atlas::new(&self.device, index == 1, size) {
                        self.atlases[index] = atlas;
                    }
                }
            }
            for upload in uploads {
                let index = usize::from(upload.color);
                let (size, bytes) = (self.atlases[index].size, if upload.color { 4 } else { 1 });
                let inside = |from: u32, length: u32| {
                    length > 0 && from.checked_add(length).is_some_and(|end| end <= size)
                };
                let (width, height) = (upload.width as usize, upload.height as usize);
                let fits = inside(upload.x, upload.width)
                    && inside(upload.y, upload.height)
                    && upload.data.len() == width * height * bytes;
                if !fits {
                    continue;
                }
                // What is being drawn is drawn from the atlases as they were.
                self.settle();
                let place = region(upload.x as usize, upload.y as usize, width, height);
                // SAFETY: the place is inside the texture, and `data` holds its
                // `height` rows of `width * bytes` bytes: both were just checked.
                unsafe {
                    self.atlases[index]
                        .texture
                        .replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                            place,
                            0,
                            NonNull::from(upload.data.as_slice()).cast(),
                            width * bytes,
                        );
                }
            }
        });
    }

    /// The commands that draw `frame` into `target` from its top left corner. They
    /// are not yet sent: commit them, or drop them, before anything else is asked
    /// of this `Gpu`. `None` when `target` is not a `BGRA8Unorm` texture that can
    /// be drawn into, or the GPU takes no commands.
    pub fn encode(&mut self, frame: &Frame, target: &Texture) -> Option<Retained<CommandBuffer>> {
        let fit = target.pixelFormat() == MTLPixelFormat::BGRA8Unorm
            && target.usage().contains(MTLTextureUsage::RenderTarget);
        if !fit {
            return None;
        }
        autoreleasepool(|_| {
            // Rotate only the instance buffers. A shared atlas write still
            // waits for all outstanding reads, including older submissions.
            if self.last.is_some() {
                let slot = &mut self.pending[self.next];
                std::mem::swap(&mut slot.lists, &mut self.lists);
                std::mem::swap(&mut slot.commands, &mut self.last);
                self.next = (self.next + 1) % self.pending.len();
                Self::wait(self.last.take());
            }
            let under = self.fill(0, bytes(&frame.under));
            let glyphs = self.fill(1, bytes(&frame.glyphs));
            let over = self.fill(2, bytes(&frame.over));

            let pass = MTLRenderPassDescriptor::renderPassDescriptor();
            // SAFETY: a render pass has a color attachment 0.
            let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
            attachment.setTexture(Some(target));
            attachment.setLoadAction(MTLLoadAction::Clear);
            let part = |value: u8| f64::from(value) / 255.0;
            attachment.setClearColor(MTLClearColor {
                red: part(frame.background.r),
                green: part(frame.background.g),
                blue: part(frame.background.b),
                alpha: 1.0,
            });

            let commands = self.queue.commandBuffer()?;
            let encoder = commands.renderCommandEncoderWithDescriptor(&pass)?;
            let size = [target.width() as f32, target.height() as f32];
            // SAFETY: `size` is the two numbers the vertex functions read at index
            // 1, copied by Metal now. The textures are the ones the glyphs' pixels
            // are read from at 0 and 1; the commands keep them alive.
            unsafe {
                encoder.setVertexBytes_length_atIndex(
                    NonNull::from(&size).cast(),
                    size_of_val(&size),
                    1,
                );
                encoder.setFragmentTexture_atIndex(Some(&self.atlases[0].texture), 0);
                encoder.setFragmentTexture_atIndex(Some(&self.atlases[1].texture), 1);
            }
            let draw = |pipeline: &Pipeline, list: Option<Retained<Buffer>>, count: usize| {
                let Some(list) = list else { return };
                encoder.setRenderPipelineState(pipeline);
                // SAFETY: the buffer holds `count` instances of what this
                // pipeline's vertex function reads at index 0, and the commands
                // keep it alive. Each instance is a strip of four corners.
                unsafe {
                    encoder.setVertexBuffer_offset_atIndex(Some(&list), 0, 0);
                    encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                        MTLPrimitiveType::TriangleStrip,
                        0,
                        4,
                        count,
                    );
                }
            };
            draw(&self.rects, under, frame.under.len());
            draw(&self.glyphs, glyphs, frame.glyphs.len());
            draw(&self.rects, over, frame.over.len());
            encoder.endEncoding();
            self.last = Some(commands.clone());
            Some(commands)
        })
    }

    /// The GPU that draws: a window's layer is given it, and hands out textures of
    /// it to draw into.
    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Draws `frame` into a picture of its size, at least one pixel each way, and
    /// waits for it. `Err` says in a sentence why there is no picture: the frame
    /// is larger than a texture can be, or the GPU did not draw.
    pub fn render(&mut self, frame: &Frame) -> Result<Image, String> {
        let (width, height) = (frame.width.max(1), frame.height.max(1));
        autoreleasepool(|_| {
            let target = self.target(width, height).ok_or_else(|| {
                format!(
                    "the GPU gives no picture of {width} by {height} pixels: \
                     the largest is {MAX_TEXTURE} each way"
                )
            })?;
            let commands = self
                .encode(frame, &target)
                .ok_or("the GPU takes no commands")?;
            commands.commit();
            // SAFETY: a method without arguments of an object that is alive. The
            // commands were committed, so the wait ends.
            unsafe { commands.waitUntilCompleted() };
            self.last = None;
            if commands.status() != MTLCommandBufferStatus::Completed {
                return Err("the GPU did not draw the picture".to_string());
            }
            Ok(read(&target))
        })
    }

    /// A texture to draw a picture into and to read it back from.
    fn target(&self, width: u32, height: u32) -> Option<Retained<Texture>> {
        let usage = MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead;
        let descriptor = descriptor(MTLPixelFormat::BGRA8Unorm, (width, height), usage)?;
        descriptor.setStorageMode(MTLStorageMode::Shared);
        self.device.newTextureWithDescriptor(&descriptor)
    }

    /// Waits until the GPU has done with the commands made last, if they were
    /// sent: until then they read the lists and the atlases, which are about to
    /// change.
    fn settle(&mut self) {
        Self::wait(self.last.take());
        for slot in &mut self.pending {
            Self::wait(slot.commands.take());
        }
    }

    fn wait(commands: Option<Retained<CommandBuffer>>) {
        let Some(last) = commands else { return };
        let status = last.status();
        if status == MTLCommandBufferStatus::Committed
            || status == MTLCommandBufferStatus::Scheduled
        {
            // SAFETY: a method without arguments of an object that is alive. The
            // commands were committed, so the wait ends.
            unsafe { last.waitUntilCompleted() };
        }
    }

    /// Copies `list` into the buffer kept for the list `index`, a larger one when
    /// it does not fit, and gives the buffer. `None` when there is nothing to
    /// draw, or no buffer to be had.
    fn fill(&mut self, index: usize, list: &[u8]) -> Option<Retained<Buffer>> {
        if list.is_empty() {
            return None;
        }
        let kept = self.lists[index]
            .take()
            .filter(|buffer| buffer.length() >= list.len());
        let buffer = match kept {
            Some(buffer) => buffer,
            None => {
                let length = list.len().checked_next_power_of_two().unwrap_or(list.len());
                let shared = MTLResourceOptions::MTLResourceStorageModeShared;
                self.device.newBufferWithLength_options(length, shared)?
            }
        };
        // SAFETY: the buffer is at least as long as `list`, memory of its own, and
        // nothing reads it now: the commands that did are done (`settle`).
        unsafe {
            let into = buffer.contents().cast::<u8>().as_ptr();
            std::ptr::copy_nonoverlapping(list.as_ptr(), into, list.len());
        }
        self.lists[index] = Some(buffer.clone());
        Some(buffer)
    }
}

/// The strips a new atlas of `size` rows of `row` bytes is filled in: where each
/// begins, and how many rows it has. A strip is about [`ZEROS`] bytes, and at
/// least one row.
fn strips(size: usize, row: usize) -> impl Iterator<Item = (usize, usize)> {
    let rows = (ZEROS / row.max(1)).clamp(1, size.max(1));
    (0..size)
        .step_by(rows)
        .map(move |y| (y, rows.min(size - y)))
}

/// The bytes of `list` as the shaders read them.
fn bytes<T: Instance>(list: &[T]) -> &[u8] {
    // SAFETY: the list is `size_of_val` bytes of memory, every one of them part of
    // a field, as `Instance` promises.
    unsafe { std::slice::from_raw_parts(list.as_ptr().cast(), size_of_val(list)) }
}

/// The part of a texture `width` by `height` texels from `x`, `y`.
fn region(x: usize, y: usize, width: usize, height: usize) -> MTLRegion {
    MTLRegion {
        origin: MTLOrigin { x, y, z: 0 },
        size: MTLSize {
            width,
            height,
            depth: 1,
        },
    }
}

/// How to make a texture of `size`: `None` when there is no texture of that size.
fn descriptor(
    format: MTLPixelFormat,
    size: (u32, u32),
    usage: MTLTextureUsage,
) -> Option<Retained<MTLTextureDescriptor>> {
    let sizes = 1..=MAX_TEXTURE;
    if !sizes.contains(&size.0) || !sizes.contains(&size.1) {
        return None;
    }
    // SAFETY: the format is one there is, and the size one a texture can have.
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            format,
            size.0 as usize,
            size.1 as usize,
            false,
        )
    };
    descriptor.setUsage(usage);
    Some(descriptor)
}

/// A texture of `size`, with nothing said about what it holds. `None` when there
/// is no texture of that size, or the GPU gives none.
fn texture(
    device: &Device,
    format: MTLPixelFormat,
    size: (u32, u32),
    usage: MTLTextureUsage,
) -> Option<Retained<Texture>> {
    let descriptor = descriptor(format, size, usage)?;
    device.newTextureWithDescriptor(&descriptor)
}

/// The pixels of a texture made by [`Gpu::target`].
fn read(target: &Texture) -> Image {
    assert!(
        target.pixelFormat() == MTLPixelFormat::BGRA8Unorm
            && target.storageMode() == MTLStorageMode::Shared,
        "not a texture to read a picture from"
    );
    let (width, height) = (target.width(), target.height());
    let mut bgra = vec![0u8; width * height * 4];
    // SAFETY: the texture has four bytes a pixel in memory the CPU reads, and
    // `bgra` has room for all its `height` rows of `width * 4` bytes.
    unsafe {
        target.getBytes_bytesPerRow_fromRegion_mipmapLevel(
            NonNull::from(bgra.as_mut_slice()).cast::<c_void>(),
            width * 4,
            region(0, 0, width, height),
            0,
        );
    }
    Image {
        width: width as u32,
        height: height as u32,
        bgra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::frame::{COLOR, MASK};
    use objc2::runtime::NSObjectProtocol;

    const BG: Rgb = Rgb::new(15, 17, 18);
    const WHITE: Rgb = Rgb::new(255, 255, 255);
    const RED: Rgb = Rgb::new(255, 0, 0);

    fn frame(width: u32, height: u32) -> Frame {
        Frame {
            width,
            height,
            background: BG,
            ..Frame::default()
        }
    }

    /// Whether each channel of `a` is within 1 of `b`'s.
    fn close(a: Rgb, b: Rgb) -> bool {
        a.r.abs_diff(b.r) <= 1 && a.g.abs_diff(b.g) <= 1 && a.b.abs_diff(b.b) <= 1
    }

    /// `over` on `under`, with `alpha` of 255 parts of it.
    fn mix(over: Rgb, under: Rgb, alpha: u8) -> Rgb {
        let channel = |over: u8, under: u8| {
            let (over, under, alpha) = (u32::from(over), u32::from(under), u32::from(alpha));
            ((over * alpha + under * (255 - alpha) + 127) / 255) as u8
        };
        Rgb::new(
            channel(over.r, under.r),
            channel(over.g, under.g),
            channel(over.b, under.b),
        )
    }

    fn rect(x: i16, y: i16, width: u16, height: u16, color: [u8; 4]) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
            color,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn quad(
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        u: u16,
        v: u16,
        color: [u8; 4],
        kind: u32,
    ) -> Quad {
        Quad {
            x,
            y,
            width,
            height,
            u,
            v,
            color,
            kind,
        }
    }

    fn mask(x: u32, y: u32, width: u32, height: u32, data: Vec<u8>) -> Upload {
        Upload {
            color: false,
            x,
            y,
            width,
            height,
            data,
        }
    }

    fn picture(x: u32, y: u32, width: u32, height: u32, data: Vec<u8>) -> Upload {
        Upload {
            color: true,
            ..mask(x, y, width, height, data)
        }
    }

    /// Has the GPU draw `commands`, and waits until it has.
    fn run(commands: &CommandBuffer) {
        commands.commit();
        // SAFETY: the commands are committed, so the wait ends.
        unsafe { commands.waitUntilCompleted() };
    }

    #[test]
    fn the_background_fills_the_target() {
        let image = Gpu::new().unwrap().render(&frame(20, 10)).unwrap();
        assert_eq!((image.width, image.height, image.bgra.len()), (20, 10, 800));
        for y in 0..10 {
            for x in 0..20 {
                assert_eq!(image.pixel(x, y), BG);
            }
        }
        assert!(image.bgra.chunks(4).all(|pixel| pixel[3] == 255));
    }

    #[test]
    fn a_rectangle_lands_exactly_where_it_was_put() {
        let mut f = frame(20, 10);
        f.under.push(rect(2, 3, 4, 5, [255, 0, 0, 255]));
        let image = Gpu::new().unwrap().render(&f).unwrap();
        for y in 0..10 {
            for x in 0..20 {
                let inside = (2..6).contains(&x) && (3..8).contains(&y);
                assert_eq!(image.pixel(x, y), if inside { RED } else { BG }, "{x},{y}");
            }
        }
    }

    #[test]
    fn a_translucent_rectangle_blends_the_values_as_they_are() {
        let mut f = frame(4, 4);
        f.under.push(rect(0, 0, 4, 4, [0, 255, 0, 128]));
        let image = Gpu::new().unwrap().render(&f).unwrap();
        let expected = mix(Rgb::new(0, 255, 0), BG, 128);
        assert!(
            close(image.pixel(1, 1), expected),
            "{:?}",
            image.pixel(1, 1)
        );
        assert!(image.bgra.chunks(4).all(|pixel| pixel[3] == 255));
    }

    #[test]
    fn a_mask_glyph_takes_its_color_from_the_quad() {
        let mut gpu = Gpu::new().unwrap();
        gpu.upload((64, 64), &[mask(5, 7, 2, 2, vec![255, 128, 0, 255])]);
        let mut f = frame(8, 8);
        let ink = Rgb::new(214, 217, 222);
        f.glyphs
            .push(quad(3, 3, 2, 2, 5, 7, [214, 217, 222, 255], MASK));
        let image = gpu.render(&f).unwrap();
        assert_eq!(image.pixel(3, 3), ink);
        assert!(close(image.pixel(4, 3), mix(ink, BG, 128)));
        assert_eq!(image.pixel(3, 4), BG);
        assert_eq!(image.pixel(4, 4), ink);
        assert_eq!(
            (
                image.pixel(2, 3),
                image.pixel(5, 3),
                image.pixel(3, 2),
                image.pixel(3, 5)
            ),
            (BG, BG, BG, BG)
        );
    }

    #[test]
    fn a_quad_that_is_half_there_draws_half_as_strongly() {
        let mut gpu = Gpu::new().unwrap();
        // Opaque orange, as a picture in colors.
        let uploads = [
            mask(0, 0, 2, 1, vec![255, 128]),
            picture(0, 0, 1, 1, vec![0, 128, 255, 255]),
        ];
        gpu.upload((8, 8), &uploads);
        let mut f = frame(3, 1);
        f.glyphs
            .push(quad(0, 0, 2, 1, 0, 0, [255, 255, 255, 128], MASK));
        // A picture in colors takes the alpha and nothing else.
        f.glyphs.push(quad(2, 0, 1, 1, 0, 0, [9, 9, 9, 128], COLOR));
        let image = gpu.render(&f).unwrap();
        let pixels = [image.pixel(0, 0), image.pixel(1, 0), image.pixel(2, 0)];
        assert!(close(pixels[0], mix(WHITE, BG, 128)), "{pixels:?}");
        assert!(close(pixels[1], mix(WHITE, BG, 64)), "{pixels:?}");
        assert!(
            close(pixels[2], mix(Rgb::new(255, 128, 0), BG, 128)),
            "{pixels:?}"
        );
    }

    #[test]
    fn a_color_glyph_keeps_its_own_colors() {
        let mut gpu = Gpu::new().unwrap();
        // Premultiplied BGRA: opaque orange, then half-transparent white.
        let data = vec![0, 128, 255, 255, 128, 128, 128, 128];
        gpu.upload((64, 64), &[picture(0, 0, 2, 1, data)]);
        let mut f = frame(4, 2);
        f.glyphs.push(quad(1, 0, 2, 1, 0, 0, [9, 9, 9, 255], COLOR));
        let image = gpu.render(&f).unwrap();
        assert_eq!(image.pixel(1, 0), Rgb::new(255, 128, 0));
        assert!(close(image.pixel(2, 0), mix(WHITE, BG, 128)));
        assert_eq!(
            (image.pixel(0, 0), image.pixel(3, 0), image.pixel(1, 1)),
            (BG, BG, BG)
        );
    }

    #[test]
    fn the_lists_are_drawn_in_order() {
        let mut gpu = Gpu::new().unwrap();
        gpu.upload((64, 64), &[mask(0, 0, 1, 1, vec![255])]);
        let mut f = frame(3, 1);
        f.under.push(rect(0, 0, 3, 1, [255, 0, 0, 255]));
        f.glyphs
            .push(quad(1, 0, 1, 1, 0, 0, [0, 255, 0, 255], MASK));
        f.glyphs
            .push(quad(2, 0, 1, 1, 0, 0, [0, 255, 0, 255], MASK));
        f.over.push(rect(2, 0, 1, 1, [0, 0, 255, 255]));
        let image = gpu.render(&f).unwrap();
        assert_eq!(
            (image.pixel(0, 0), image.pixel(1, 0), image.pixel(2, 0)),
            (RED, Rgb::new(0, 255, 0), Rgb::new(0, 0, 255))
        );
        // Within a list, later ones lie on earlier ones.
        let mut f = frame(1, 1);
        f.under.push(rect(0, 0, 1, 1, [255, 0, 0, 255]));
        f.under.push(rect(0, 0, 1, 1, [0, 0, 255, 255]));
        assert_eq!(gpu.render(&f).unwrap().pixel(0, 0), Rgb::new(0, 0, 255));
    }

    #[test]
    fn what_reaches_outside_the_target_is_cut_off() {
        let mut gpu = Gpu::new().unwrap();
        gpu.upload((64, 64), &[mask(0, 0, 2, 2, vec![255; 4])]);
        let mut f = frame(3, 3);
        f.under.push(rect(-5, -5, 6, 6, [255, 0, 0, 255]));
        f.glyphs
            .push(quad(2, 2, 2, 2, 0, 0, [0, 255, 0, 255], MASK));
        f.over.push(rect(
            i16::MAX,
            i16::MIN,
            u16::MAX,
            u16::MAX,
            [0, 0, 255, 255],
        ));
        let image = gpu.render(&f).unwrap();
        assert_eq!(
            (image.pixel(0, 0), image.pixel(1, 1), image.pixel(2, 2)),
            (RED, BG, Rgb::new(0, 255, 0))
        );
        // The largest rectangle there is covers everything.
        let mut f = frame(3, 3);
        f.over.push(rect(
            i16::MIN,
            i16::MIN,
            u16::MAX,
            u16::MAX,
            [0, 0, 255, 255],
        ));
        let image = gpu.render(&f).unwrap();
        assert_eq!(
            (image.pixel(0, 0), image.pixel(2, 2)),
            (Rgb::new(0, 0, 255), Rgb::new(0, 0, 255))
        );
    }

    #[test]
    fn a_target_of_one_pixel_still_draws() {
        let mut gpu = Gpu::new().unwrap();
        let image = gpu.render(&frame(1, 1)).unwrap();
        assert_eq!((image.width, image.height, image.pixel(0, 0)), (1, 1, BG));
        let image = gpu.render(&frame(0, 0)).unwrap();
        assert_eq!((image.width, image.height), (1, 1));
        let image = gpu.render(&frame(0, 7)).unwrap();
        assert_eq!((image.width, image.height), (1, 7));
    }

    #[test]
    fn a_frame_larger_than_any_texture_is_an_error() {
        let mut gpu = Gpu::new().unwrap();
        for (width, height) in [(16_385, 1), (1, 16_385), (u32::MAX, u32::MAX)] {
            let error = gpu.render(&frame(width, height)).unwrap_err();
            assert!(error.contains(&width.to_string()), "{error}");
        }
        // The largest there is draws.
        let image = gpu.render(&frame(16_384, 2)).unwrap();
        assert_eq!((image.width, image.height), (16_384, 2));
        assert_eq!(image.pixel(16_383, 1), BG);
    }

    #[test]
    fn glyphs_drawn_before_anything_was_uploaded_draw_nothing() {
        let mut f = frame(4, 4);
        f.glyphs.push(quad(0, 0, 4, 4, 0, 0, [255; 4], MASK));
        f.glyphs.push(quad(0, 0, 4, 4, 0, 0, [255; 4], COLOR));
        let image = Gpu::new().unwrap().render(&f).unwrap();
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(image.pixel(x, y), BG, "{x},{y}");
            }
        }
    }

    #[test]
    fn the_atlas_can_change_size_between_frames() {
        let mut gpu = Gpu::new().unwrap();
        gpu.upload((32, 32), &[mask(31, 31, 1, 1, vec![255])]);
        let mut f = frame(2, 1);
        f.glyphs.push(quad(0, 0, 1, 1, 31, 31, [255; 4], MASK));
        assert_eq!(gpu.render(&f).unwrap().pixel(0, 0), WHITE);
        gpu.upload((64, 32), &[mask(63, 63, 1, 1, vec![255])]);
        assert_eq!(
            gpu.render(&f).unwrap().pixel(0, 0),
            BG,
            "the old picture did not move to the new atlas"
        );
        f.glyphs[0].u = 63;
        f.glyphs[0].v = 63;
        assert_eq!(gpu.render(&f).unwrap().pixel(0, 0), WHITE);
        // The same for the atlas of colors, which had none until now.
        gpu.upload((64, 32), &[picture(31, 31, 1, 1, vec![255; 4])]);
        f.glyphs[0] = quad(0, 0, 1, 1, 31, 31, [0, 0, 0, 255], COLOR);
        assert_eq!(gpu.render(&f).unwrap().pixel(0, 0), WHITE);
        gpu.upload((64, 16), &[]);
        assert_eq!(gpu.render(&f).unwrap().pixel(0, 0), BG);
        // Sizes that are not sizes harm nothing.
        gpu.upload((0, 0), &[mask(0, 0, 1, 1, vec![255])]);
        let _ = gpu.render(&f).unwrap();
    }

    #[test]
    fn a_new_atlas_holds_nothing_of_the_last_one() {
        let mut gpu = Gpu::new().unwrap();
        let mut f = frame(64, 64);
        f.glyphs.push(quad(0, 0, 64, 64, 0, 0, [255; 4], MASK));
        f.glyphs.push(quad(0, 0, 64, 64, 0, 0, [255; 4], COLOR));
        for round in 0..20 {
            let full = [
                mask(0, 0, 64, 64, vec![255; 64 * 64]),
                picture(0, 0, 64, 64, vec![255; 64 * 64 * 4]),
            ];
            gpu.upload((64, 64), &full);
            assert_eq!(gpu.render(&f).unwrap().pixel(63, 63), WHITE);
            // Another size, and the first again: new textures both times.
            gpu.upload((32, 32), &[]);
            gpu.upload((64, 64), &[]);
            let image = gpu.render(&f).unwrap();
            let empty = (0..64).all(|y| (0..64).all(|x| image.pixel(x, y) == BG));
            assert!(empty, "round {round}");
        }
    }

    #[test]
    fn uploads_that_do_not_fit_their_atlas_are_left_out() {
        let mut gpu = Gpu::new().unwrap();
        let uploads = [
            mask(7, 7, 2, 1, vec![255; 2]),        // one texel too far right
            mask(7, 7, 1, 2, vec![255; 2]),        // one too far down
            mask(0, 0, 2, 2, vec![255; 3]),        // too few bytes
            mask(0, 0, 2, 2, vec![255; 5]),        // too many
            mask(u32::MAX, 0, 2, 1, vec![255; 2]), // further than numbers go
            mask(0, u32::MAX, 1, 2, vec![255; 2]),
            mask(0, 0, 0, 1, vec![]),
            mask(0, 0, 1, 0, vec![]),
            picture(0, 0, 1, 1, vec![255]), // a mask's bytes for a picture in colors
            mask(0, 0, 1, 1, vec![255; 4]), // and the other way round
            mask(3, 3, 1, 1, vec![255]),    // this one fits
        ];
        gpu.upload((8, 8), &uploads);
        let mut f = frame(8, 8);
        f.glyphs.push(quad(0, 0, 8, 8, 0, 0, [255; 4], MASK));
        f.glyphs.push(quad(0, 0, 8, 8, 0, 0, [255; 4], COLOR));
        let image = gpu.render(&f).unwrap();
        for y in 0..8 {
            for x in 0..8 {
                let expected = if (x, y) == (3, 3) { WHITE } else { BG };
                assert_eq!(image.pixel(x, y), expected, "{x},{y}");
            }
        }
    }

    #[test]
    fn a_glyph_that_points_outside_its_atlas_draws_nothing_there() {
        let mut gpu = Gpu::new().unwrap();
        // Masks that let everything through, and pictures of opaque blue.
        let blue = Rgb::new(0, 0, 255);
        let uploads = [
            mask(0, 0, 4, 4, vec![255; 16]),
            picture(0, 0, 4, 4, [255, 0, 0, 255].repeat(16)),
        ];
        gpu.upload((4, 4), &uploads);
        let mut f = frame(8, 2);
        // The first two texels of each are the last two of its atlas.
        f.glyphs.push(quad(0, 0, 4, 1, 2, 3, [255; 4], MASK));
        f.glyphs.push(quad(4, 0, 4, 1, 2, 3, [255; 4], COLOR));
        // All of these are beyond it.
        f.glyphs
            .push(quad(0, 1, 8, 1, u16::MAX, u16::MAX, [255; 4], MASK));
        f.glyphs.push(quad(0, 1, 8, 1, 0, 4, [255; 4], MASK));
        f.glyphs.push(quad(0, 1, 8, 1, 4, 0, [255; 4], COLOR));
        f.glyphs.push(quad(0, 1, 8, 1, 0, 0, [255; 4], 7));
        let image = gpu.render(&f).unwrap();
        let top: Vec<Rgb> = (0..8).map(|x| image.pixel(x, 0)).collect();
        assert_eq!(top, [WHITE, WHITE, BG, BG, blue, blue, BG, BG]);
        // A kind that is not one reads the masks.
        let bottom: Vec<Rgb> = (0..8).map(|x| image.pixel(x, 1)).collect();
        assert_eq!(bottom, [WHITE, WHITE, WHITE, WHITE, BG, BG, BG, BG]);
    }

    #[test]
    fn a_frame_is_drawn_from_the_top_left_corner_of_a_target_of_any_size() {
        let mut gpu = Gpu::new().unwrap();
        for (width, height) in [(2, 2), (4, 3), (40, 30)] {
            let target = gpu.target(4, 3).unwrap();
            let mut f = frame(width, height);
            f.under.push(rect(1, 1, 1, 1, [255, 0, 0, 255]));
            run(&gpu.encode(&f, &target).unwrap());
            let image = read(&target);
            assert_eq!((image.width, image.height), (4, 3));
            for y in 0..3 {
                for x in 0..4 {
                    let expected = if (x, y) == (1, 1) { RED } else { BG };
                    assert_eq!(
                        image.pixel(x, y),
                        expected,
                        "{x},{y} of a {width}x{height} frame"
                    );
                }
            }
        }
    }

    #[test]
    fn a_texture_that_cannot_be_drawn_into_is_refused() {
        let mut gpu = Gpu::new().unwrap();
        let read_only = texture(
            &gpu.device,
            MTLPixelFormat::BGRA8Unorm,
            (4, 4),
            MTLTextureUsage::ShaderRead,
        )
        .unwrap();
        assert!(gpu.encode(&frame(4, 4), &read_only).is_none());
        let other_format = texture(
            &gpu.device,
            MTLPixelFormat::RGBA8Unorm,
            (4, 4),
            MTLTextureUsage::RenderTarget,
        )
        .unwrap();
        assert!(gpu.encode(&frame(4, 4), &other_format).is_none());
        assert!(
            gpu.encode(&frame(4, 4), &gpu.target(4, 4).unwrap())
                .is_some()
        );
    }

    #[test]
    fn a_frame_on_its_way_is_not_changed_by_the_next() {
        let mut gpu = Gpu::new().unwrap();
        // Every pixel a rectangle and a glyph of its own.
        let filled = |color: [u8; 4]| {
            let mut f = frame(200, 200);
            for i in 0..40_000 {
                let (x, y) = ((i % 200) as i16, (i / 200) as i16);
                f.under.push(rect(x, y, 1, 1, [9, 9, 9, 255]));
                f.glyphs.push(quad(x, y, 1, 1, 0, 0, color, MASK));
            }
            f
        };
        let blue = Rgb::new(0, 0, 255);
        let (first, second) = (filled([255, 0, 0, 255]), filled([0, 0, 255, 255]));
        for round in 0..20 {
            gpu.upload((8, 8), &[mask(0, 0, 1, 1, vec![255])]);
            let targets = (gpu.target(200, 200).unwrap(), gpu.target(200, 200).unwrap());
            gpu.encode(&first, &targets.0).unwrap().commit();
            // At once the next frame: other glyphs, and every other time another
            // picture in the atlas.
            let fainter = round % 2 == 1;
            if fainter {
                gpu.upload((8, 8), &[mask(0, 0, 1, 1, vec![128])]);
            }
            run(&gpu.encode(&second, &targets.1).unwrap());
            let image = read(&targets.0);
            let wrong = (0..200u32)
                .flat_map(|y| (0..200u32).map(move |x| (x, y)))
                .filter(|&(x, y)| image.pixel(x, y) != RED)
                .count();
            assert_eq!(
                wrong, 0,
                "round {round}: pixels of the first frame that are not its own"
            );
            let expected = match fainter {
                true => mix(blue, Rgb::new(9, 9, 9), 128),
                false => blue,
            };
            let last = read(&targets.1).pixel(199, 199);
            assert!(close(last, expected), "round {round}: {last:?}");
        }
    }

    #[test]
    fn a_new_frame_gets_its_own_buffer_while_the_gpu_reads_the_first() {
        let mut gpu = Gpu::new().unwrap();
        let first = gpu.target(1024, 1024).unwrap();
        let next = gpu.target(1024, 1024).unwrap();
        let mut slow = frame(1024, 1024);
        slow.under
            .resize(192, rect(0, 0, 1024, 1024, [240, 0, 0, 128]));
        let mut quick = frame(1024, 1024);
        quick.under.push(rect(0, 0, 1, 1, [0, 255, 0, 255]));
        let pending = gpu.encode(&slow, &first).unwrap();
        let first_list = gpu.lists[0].clone().unwrap();
        pending.commit();
        let second = gpu.encode(&quick, &next).unwrap();
        let second_list = gpu.lists[0].clone().unwrap();
        run(&second);
        assert!(
            !std::ptr::eq(&*first_list, &*second_list),
            "reused the first frame's buffer"
        );
        assert_eq!(read(&next).pixel(0, 0), Rgb::new(0, 255, 0));
        assert!(read(&first).pixel(0, 0).r > 230);
    }

    #[test]
    fn a_frame_the_gpu_is_busy_drawing_is_not_changed_either() {
        let mut gpu = Gpu::new().unwrap();
        // A frame that takes its time: glyphs as large as the target, one on the
        // other. What a pixel ends up as is what its last glyph read.
        let mut slow = frame(1024, 1024);
        for _ in 0..192 {
            slow.glyphs
                .push(quad(0, 0, 1024, 1024, 0, 0, [255, 0, 0, 255], MASK));
        }
        let mut busy = 0;
        let (full, empty) = (vec![255; 1 << 20], vec![0; 1 << 20]);
        for round in 0..6 {
            gpu.upload((1024, 8), &[mask(0, 0, 1024, 1024, full.clone())]);
            let target = gpu.target(1024, 1024).unwrap();
            let commands = gpu.encode(&slow, &target).unwrap();
            commands.commit();
            commands.waitUntilScheduled();
            busy += usize::from(commands.status() == MTLCommandBufferStatus::Scheduled);
            // The GPU is at it. Now the atlas changes under it.
            gpu.upload((1024, 8), &[mask(0, 0, 1024, 1024, empty.clone())]);
            assert_eq!(
                commands.status(),
                MTLCommandBufferStatus::Completed,
                "round {round}: the picture changed before the frame was drawn"
            );
            let image = read(&target);
            let wrong = image
                .bgra
                .chunks(4)
                .filter(|pixel| pixel != &[0, 0, 255, 255])
                .count();
            assert_eq!(wrong, 0, "round {round}");
        }
        assert!(
            busy > 0,
            "the GPU was never caught at work: the frame is too light to tell"
        );
    }

    #[test]
    fn drawing_many_frames_keeps_nothing_of_them() {
        // What a frame's commands need is let go of when they are done, on a
        // thread that never empties an autorelease pool of its own.
        let mut gpu = Gpu::new().unwrap();
        let target = gpu.target(4, 4).unwrap();
        let mut f = frame(4, 4);
        f.under.push(rect(0, 0, 1, 1, [255, 0, 0, 255]));
        run(&gpu.encode(&f, &target).unwrap());
        let before = target.retainCount();
        for _ in 0..200 {
            run(&gpu.encode(&f, &target).unwrap());
            gpu.upload((8, 8), &[mask(0, 0, 1, 1, vec![255])]);
        }
        let after = target.retainCount();
        assert!(
            after <= before + 2,
            "{before} holders before, {after} after"
        );
    }

    #[test]
    fn commands_that_were_never_sent_do_not_hold_up_the_next_frame() {
        let mut gpu = Gpu::new().unwrap();
        let target = gpu.target(2, 2).unwrap();
        drop(gpu.encode(&frame(2, 2), &target));
        let kept = gpu.encode(&frame(2, 2), &target).unwrap();
        gpu.upload((8, 8), &[mask(0, 0, 1, 1, vec![255])]);
        assert_eq!(gpu.render(&frame(2, 2)).unwrap().pixel(0, 0), BG);
        drop(kept);
    }

    #[test]
    fn many_frames_of_many_quads_draw() {
        let mut gpu = Gpu::new().unwrap();
        gpu.upload((64, 64), &[mask(0, 0, 1, 1, vec![255])]);
        for count in [1usize, 40_000, 3, 90_000] {
            let mut f = frame(300, 300);
            for i in 0..count {
                let (x, y) = ((i % 300) as i16, (i / 300 % 300) as i16);
                f.under.push(rect(x, y, 1, 1, [9, 9, 9, 255]));
                f.glyphs.push(quad(x, y, 1, 1, 0, 0, [255; 4], MASK));
            }
            let image = gpu.render(&f).unwrap();
            assert_eq!(image.pixel(0, 0), WHITE, "{count}");
            let last = if count == 90_000 { WHITE } else { BG };
            assert_eq!(image.pixel(299, 299), last, "{count}");
        }
    }

    #[test]
    fn the_buffers_of_the_lists_are_kept_and_grow_in_steps() {
        let mut gpu = Gpu::new().unwrap();
        let mut f = frame(4, 4);
        let mut buffers = Vec::new();
        for count in [100, 100, 101, 5, 0, 170, 171, 100] {
            f.under.clear();
            f.under.resize(count, rect(0, 0, 1, 1, [255, 0, 0, 255]));
            let expected = if count == 0 { BG } else { RED };
            assert_eq!(gpu.render(&f).unwrap().pixel(0, 0), expected, "{count}");
            let buffer = gpu.lists[0].as_ref().expect("a buffer is kept");
            buffers.push((Retained::as_ptr(buffer), buffer.length()));
        }
        // 100 rectangles are 1200 bytes, in a buffer of 2048: so are 101 and 170.
        // 171 need a larger one, which then stays.
        assert_eq!(buffers[0].1, 2048);
        assert!(
            buffers[..6].iter().all(|buffer| *buffer == buffers[0]),
            "{buffers:?}"
        );
        assert_eq!(buffers[6].1, 4096);
        assert_eq!(buffers[7], buffers[6]);
        assert!(
            gpu.lists[1].is_none() && gpu.lists[2].is_none(),
            "nothing was drawn from them"
        );
    }

    #[test]
    fn a_new_atlas_is_filled_in_strips_that_cover_it_once() {
        for size in [1usize, 2, 16, 255, 349, 350, 1024, 3000, 4096, 16_384] {
            for bytes in [1usize, 4] {
                let row = size * bytes;
                let all: Vec<(usize, usize)> = strips(size, row).collect();
                let mut next = 0;
                for &(y, rows) in &all {
                    assert_eq!(y, next, "{size} {bytes}: {all:?}");
                    assert!((1..=all[0].1).contains(&rows), "{size} {bytes}: {all:?}");
                    assert!(rows * row <= ZEROS.max(row), "{size} {bytes}: {all:?}");
                    next = y + rows;
                }
                assert_eq!(next, size, "{size} {bytes}: {all:?}");
                // Every strip but the last is as large as a strip may be.
                let full = |rows: usize| rows == size || (rows + 1) * row > ZEROS;
                assert!(
                    all.iter().rev().skip(1).all(|&(_, rows)| full(rows)),
                    "{size} {bytes}"
                );
            }
        }
        assert_eq!(strips(4, 4).collect::<Vec<_>>(), [(0, 4)]);
        assert_eq!(strips(3000, 3000).count(), 9);
        assert_eq!(strips(3000, 3000).last(), Some((2792, 208)));
        assert_eq!(
            strips(16_384, 65_536).take(2).collect::<Vec<_>>(),
            [(0, 16), (16, 16)]
        );
        // Rows longer than a strip go one at a time.
        assert_eq!(strips(2, 3 << 20).collect::<Vec<_>>(), [(0, 1), (1, 1)]);
    }

    #[test]
    fn a_large_atlas_takes_pictures_in_its_last_corner() {
        // Neither size is a whole number of strips.
        let mut gpu = Gpu::new().unwrap();
        let uploads = [
            mask(2999, 2999, 1, 1, vec![255]),
            picture(1099, 1099, 1, 1, vec![255, 0, 0, 255]),
        ];
        gpu.upload((3000, 1100), &uploads);
        let mut f = frame(4, 1);
        f.glyphs.push(quad(0, 0, 2, 1, 2998, 2999, [255; 4], MASK));
        f.glyphs.push(quad(2, 0, 2, 1, 1098, 1099, [255; 4], COLOR));
        let image = gpu.render(&f).unwrap();
        let row: Vec<Rgb> = (0..4).map(|x| image.pixel(x, 0)).collect();
        assert_eq!(row, [BG, WHITE, BG, Rgb::new(0, 0, 255)]);
    }

    #[test]
    fn only_a_picture_is_read_back() {
        let gpu = Gpu::new().unwrap();
        let made = |format: MTLPixelFormat, storage: MTLStorageMode| {
            let descriptor = descriptor(format, (2, 2), MTLTextureUsage::ShaderRead).unwrap();
            descriptor.setStorageMode(storage);
            gpu.device.newTextureWithDescriptor(&descriptor).unwrap()
        };
        let refused = |texture: &Texture| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(texture))).is_err()
        };
        // One byte a pixel, and pixels only the GPU reads.
        assert!(refused(&made(
            MTLPixelFormat::R8Unorm,
            MTLStorageMode::Shared
        )));
        assert!(refused(&made(
            MTLPixelFormat::BGRA8Unorm,
            MTLStorageMode::Private
        )));
        let picture = read(&made(MTLPixelFormat::BGRA8Unorm, MTLStorageMode::Shared));
        assert_eq!(
            (picture.width, picture.height, picture.bgra.len()),
            (2, 2, 16)
        );
    }

    #[test]
    fn metal_finds_nothing_wrong_with_how_it_is_used() {
        // Asked to, Metal checks every call and every read of a shader, and ends
        // the process at the first one that is wrong. The tests of this module
        // run once more like that, in a process of their own.
        const CHECKED: &str = "TERMY_TEST_METAL_CHECKED";
        if std::env::var_os(CHECKED).is_some() {
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("render::metal::tests::")
            .env("MTL_DEBUG_LAYER", "1")
            .env("MTL_SHADER_VALIDATION", "1")
            .env(CHECKED, "1")
            .output()
            .unwrap();
        let (said, results) = (
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout),
        );
        assert!(
            output.status.success(),
            "{}\n{said}\n{results}",
            output.status
        );
        assert!(
            said.contains("Metal API Validation Enabled"),
            "Metal did not check: {said}"
        );
        assert!(
            said.contains("Metal GPU Validation Enabled"),
            "no shader was checked: {said}"
        );
    }

    #[test]
    #[cfg(termy_metallib)]
    fn precompiled_and_source_shaders_render_the_same_frame() {
        let mut compiled = Gpu::with_shaders("").unwrap();
        let mut source = Gpu::with_shaders(include_str!("shaders.metal")).unwrap();
        let mut scene = frame(28, 22);
        scene.under.push(rect(3, 4, 10, 9, [0, 255, 0, 255]));
        scene
            .glyphs
            .push(quad(3, 4, 1, 1, 0, 0, [255, 0, 0, 255], MASK));
        for gpu in [&mut compiled, &mut source] {
            gpu.upload((4, 4), &[mask(0, 0, 1, 1, vec![148])]);
        }
        assert_eq!(
            compiled.render(&scene).unwrap(),
            source.render(&scene).unwrap()
        );
    }

    #[test]
    fn shaders_that_do_not_compile_are_an_error() {
        let error = Gpu::with_shaders("this is not a shader")
            .err()
            .expect("an error");
        assert!(error.starts_with("the shaders do not compile: "), "{error}");
        // They compile, and lack what is drawn with.
        let error = Gpu::with_shaders("#include <metal_stdlib>\n")
            .err()
            .expect("an error");
        assert!(error.contains("vs_rect"), "{error}");
    }

    #[test]
    fn a_pixel_is_read_as_red_green_and_blue() {
        let image = Image {
            width: 2,
            height: 2,
            bgra: vec![1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255],
        };
        assert_eq!(image.pixel(0, 0), Rgb::new(3, 2, 1));
        assert_eq!(image.pixel(1, 0), Rgb::new(6, 5, 4));
        assert_eq!(image.pixel(0, 1), Rgb::new(9, 8, 7));
        assert_eq!(image.pixel(1, 1), Rgb::new(12, 11, 10));
        assert!(std::panic::catch_unwind(|| image.pixel(2, 0)).is_err());
        assert!(std::panic::catch_unwind(|| image.pixel(0, 2)).is_err());
    }
}
