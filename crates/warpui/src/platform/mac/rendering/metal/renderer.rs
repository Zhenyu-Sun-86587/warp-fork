use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::mem;
use std::ptr::NonNull;
use std::sync::Once;

use dispatch2::DispatchData;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLBlitCommandEncoder, MTLBuffer, MTLClearColor,
    MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLDevice, MTLDrawable, MTLFunction,
    MTLIndexType, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType,
    MTLRegion, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLResourceOptions, MTLScissorRect, MTLSize, MTLStorageMode,
    MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
};
use objc2_quartz_core::CAMetalDrawable;
use pathfinder_color::{ColorF, ColorU};
use pathfinder_geometry::rect::{RectF, RectI};
use pathfinder_geometry::vector::{Vector2F, vec2f};
use warp_errors::report_error;
use warpui_core::WindowId;
use warpui_core::elements::Fill;
use warpui_core::fonts::{self, RasterizedGlyph, SubpixelAlignment, canvas};
use warpui_core::platform::CapturedFrame;
use warpui_core::rendering::texture_cache::TextureCache;
use warpui_core::rendering::{self};
use warpui_core::scene::{
    BackdropGlass, CornerRadius, GlyphFade, GlyphKey, Icon, Image, Layer, Scene, SpecularRim,
};

use super::frame_capture::capture_frame;
use crate::platform::mac::rendering::renderer::Device;
use crate::platform::mac::window::WindowState;
use crate::rendering::atlas::{AllocatedRegion, TextureId};
use crate::rendering::{GlyphCache, GlyphRasterBoundsFn, RasterizeGlyphFn, get_best_dash_gap};

const METAL_LIB_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/shaders.metallib"));
const GLASS_TARGETS_IDLE_FRAME_LIMIT: u32 = 120;
const MAX_INLINE_METAL_BYTES: usize = 4096;
const MAX_OFFSCREEN_TEXTURE_DIM: usize = 8192;
const ROI_TEXTURE_BUCKET_PX: usize = 64;
const ROI_SHRINK_IDLE_FRAMES: u32 = 60;
static WRITE_LIB_TO_FILE: Once = Once::new();

/// A structure to help manage a single rendering pass.
struct RenderPass<'a> {
    drawable: &'a ProtocolObject<dyn CAMetalDrawable>,
    buffer: Retained<ProtocolObject<dyn MTLCommandBuffer>>,
    encoder: Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>,
    encoding_finished: bool,
}

impl<'a> RenderPass<'a> {
    fn new(
        command_queue: &ProtocolObject<dyn MTLCommandQueue>,
        drawable: &'a ProtocolObject<dyn CAMetalDrawable>,
    ) -> Self {
        let buffer = command_queue
            .commandBuffer()
            .expect("command queue should always vend a command buffer");
        let encoder = buffer
            .renderCommandEncoderWithDescriptor(&Self::create_descriptor(drawable))
            .expect("command buffer should always vend a render command encoder");
        Self {
            drawable,
            buffer,
            encoder,
            encoding_finished: false,
        }
    }

    /// Finishes a render pass with optional frame capture.
    ///
    /// If this is not called, the encoded commands will not be executed and the
    /// drawable will not be updated.
    ///
    /// Returns the captured frame data if capture was requested.
    fn finish_with_capture(
        mut self,
        drawable_size: pathfinder_geometry::vector::Vector2F,
        should_capture: bool,
        presents_with_transaction: bool,
    ) -> Option<CapturedFrame> {
        self.encoder.endEncoding();
        self.encoding_finished = true;

        // If we're able to do asynchronous presentation, do so - it allows us to avoid
        // blocking on the GPU for the duration of the frame.
        if !should_capture && !presents_with_transaction {
            self.buffer
                .presentDrawable(ProtocolObject::from_ref(self.drawable));
            self.buffer.commit();
            return None;
        }

        // Otherwise, commit the buffer and wait for it to complete before continuing.
        self.buffer.commit();
        self.buffer.waitUntilCompleted();

        let capture = if should_capture {
            let texture = self.drawable.texture();
            capture_frame(&texture, drawable_size)
        } else {
            None
        };

        self.drawable.present();
        capture
    }

    /// Creates a descriptor for a pass that renders into the provided texture.
    fn create_texture_descriptor(
        texture: &ProtocolObject<dyn MTLTexture>,
        load_action: MTLLoadAction,
    ) -> Retained<MTLRenderPassDescriptor> {
        let descriptor = MTLRenderPassDescriptor::new();

        // SAFETY: index 0 is always a valid color attachment slot.
        let color_attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
        color_attachment.setTexture(Some(texture));
        color_attachment.setLoadAction(load_action);
        color_attachment.setStoreAction(MTLStoreAction::Store);
        color_attachment.setClearColor(MTLClearColor {
            red: 0.,
            green: 0.,
            blue: 0.,
            alpha: 0.,
        });

        descriptor
    }

    /// Creates a descriptor for a pass that renders into the provided drawable.
    fn create_descriptor(
        drawable: &ProtocolObject<dyn CAMetalDrawable>,
    ) -> Retained<MTLRenderPassDescriptor> {
        Self::create_texture_descriptor(&drawable.texture(), MTLLoadAction::Clear)
    }
}

impl Drop for RenderPass<'_> {
    fn drop(&mut self) {
        // Make sure that `end_encoding()` is called, even if a panic occurs
        // during rendering.
        if !self.encoding_finished {
            self.encoder.endEncoding();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PixelRoi {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl PixelRoi {
    fn from_bounds_padded(
        bounds: RectF,
        pad_px: isize,
        max_w: usize,
        max_h: usize,
    ) -> Option<Self> {
        let max_w = max_w as isize;
        let max_h = max_h as isize;
        let x0 = (bounds.min_x().floor() as isize - pad_px).clamp(0, max_w) as usize;
        let y0 = (bounds.min_y().floor() as isize - pad_px).clamp(0, max_h) as usize;
        let x1 = (bounds.max_x().ceil() as isize + pad_px).clamp(0, max_w) as usize;
        let y1 = (bounds.max_y().ceil() as isize + pad_px).clamp(0, max_h) as usize;
        (x1 > x0 && y1 > y0).then_some(Self { x0, y0, x1, y1 })
    }

    fn width(&self) -> usize {
        self.x1 - self.x0
    }

    fn height(&self) -> usize {
        self.y1 - self.y0
    }

    fn area(&self) -> usize {
        self.width().saturating_mul(self.height())
    }

    fn contains(&self, other: Self) -> bool {
        self.x0 <= other.x0 && self.y0 <= other.y0 && self.x1 >= other.x1 && self.y1 >= other.y1
    }

    fn union(&self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct RoiUvMapping {
    roi_origin: Vector2F,
    backdrop_inv_size: Vector2F,
    backdrop_uv_min: Vector2F,
    backdrop_uv_max: Vector2F,
    blur_uv_scale: Vector2F,
    blur_uv_min: Vector2F,
    blur_uv_max: Vector2F,
}

impl RoiUvMapping {
    fn new(
        roi: PixelRoi,
        cap_w: usize,
        cap_h: usize,
        blur_cap_w: usize,
        blur_cap_h: usize,
    ) -> Self {
        let roi_w = roi.width() as f32;
        let roi_h = roi.height() as f32;
        let cap_w_f = cap_w as f32;
        let cap_h_f = cap_h as f32;
        let blur_w = roi.width().div_ceil(2) as f32;
        let blur_h = roi.height().div_ceil(2) as f32;
        let blur_cap_w_f = blur_cap_w as f32;
        let blur_cap_h_f = blur_cap_h as f32;

        Self {
            roi_origin: vec2f(roi.x0 as f32, roi.y0 as f32),
            backdrop_inv_size: vec2f(1.0 / cap_w_f, 1.0 / cap_h_f),
            backdrop_uv_min: vec2f(0.5 / cap_w_f, 0.5 / cap_h_f),
            backdrop_uv_max: vec2f(
                (roi_w - 0.5).max(0.5) / cap_w_f,
                (roi_h - 0.5).max(0.5) / cap_h_f,
            ),
            blur_uv_scale: vec2f(
                blur_w / (roi_w * blur_cap_w_f),
                blur_h / (roi_h * blur_cap_h_f),
            ),
            blur_uv_min: vec2f(0.5 / blur_cap_w_f, 0.5 / blur_cap_h_f),
            blur_uv_max: vec2f(
                (blur_w - 0.5).max(0.5) / blur_cap_w_f,
                (blur_h - 0.5).max(0.5) / blur_cap_h_f,
            ),
        }
    }
}

fn roi_bucket_size(dim: usize, max_dim: usize) -> usize {
    dim.max(1)
        .next_multiple_of(ROI_TEXTURE_BUCKET_PX)
        .min(max_dim)
}

struct RoiGlassBuffers {
    cap_w: usize,
    cap_h: usize,
    blur_cap_w: usize,
    blur_cap_h: usize,
    oversized_frames: u32,
    backdrop_texture: Retained<ProtocolObject<dyn MTLTexture>>,
    blur_ping_texture: Retained<ProtocolObject<dyn MTLTexture>>,
    blur_pong_texture: Retained<ProtocolObject<dyn MTLTexture>>,
}

impl RoiGlassBuffers {
    fn try_new(
        device: &ProtocolObject<dyn MTLDevice>,
        pixel_format: MTLPixelFormat,
        cap_w: usize,
        cap_h: usize,
    ) -> Option<Self> {
        let blur_cap_w = cap_w.div_ceil(2).max(1);
        let blur_cap_h = cap_h.div_ceil(2).max(1);
        let rt_read = MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead;
        Some(Self {
            cap_w,
            cap_h,
            blur_cap_w,
            blur_cap_h,
            oversized_frames: 0,
            backdrop_texture: try_create_private_texture(
                device,
                pixel_format,
                cap_w,
                cap_h,
                MTLTextureUsage::ShaderRead,
            )?,
            blur_ping_texture: try_create_private_texture(
                device,
                pixel_format,
                blur_cap_w,
                blur_cap_h,
                rt_read,
            )?,
            blur_pong_texture: try_create_private_texture(
                device,
                pixel_format,
                blur_cap_w,
                blur_cap_h,
                rt_read,
            )?,
        })
    }
}

struct WindowGlassTargets {
    width: usize,
    height: usize,
    idle_frames: u32,
    scene_texture: Retained<ProtocolObject<dyn MTLTexture>>,
    roi_buffers: Option<RoiGlassBuffers>,
}

impl WindowGlassTargets {
    fn try_new(
        device: &ProtocolObject<dyn MTLDevice>,
        pixel_format: MTLPixelFormat,
        width: usize,
        height: usize,
    ) -> Option<Self> {
        let rt_read = MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead;
        Some(Self {
            width,
            height,
            idle_frames: 0,
            scene_texture: try_create_private_texture(
                device,
                pixel_format,
                width,
                height,
                rt_read,
            )?,
            roi_buffers: None,
        })
    }

    fn ensure_roi_buffers(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        pixel_format: MTLPixelFormat,
        roi_w: usize,
        roi_h: usize,
    ) -> Option<&RoiGlassBuffers> {
        let target_w = roi_bucket_size(roi_w, self.width);
        let target_h = roi_bucket_size(roi_h, self.height);

        let needs_recreate = match &mut self.roi_buffers {
            None => true,
            Some(bufs) if bufs.cap_w < roi_w || bufs.cap_h < roi_h => true,
            Some(bufs) => {
                let current_area = bufs.cap_w.saturating_mul(bufs.cap_h);
                let target_area = target_w.saturating_mul(target_h);
                if current_area > target_area.saturating_mul(4) {
                    bufs.oversized_frames = bufs.oversized_frames.saturating_add(1);
                    bufs.oversized_frames >= ROI_SHRINK_IDLE_FRAMES
                } else {
                    bufs.oversized_frames = 0;
                    false
                }
            }
        };

        if needs_recreate {
            self.roi_buffers = RoiGlassBuffers::try_new(device, pixel_format, target_w, target_h);
        }
        self.roi_buffers.as_ref()
    }
}

/// A set of resources necessary for rendering that retain state across frames.
struct Resources {
    color_pixel_format: MTLPixelFormat,
    draw_rects_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    draw_images_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    draw_glyphs_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    draw_liquid_glass_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    draw_specular_rim_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    kawase_blur_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    present_texture_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    quad_vertices: Retained<ProtocolObject<dyn MTLBuffer>>,
    quad_indices: Retained<ProtocolObject<dyn MTLBuffer>>,
    glyph_cache: GlyphCache<Retained<ProtocolObject<dyn MTLTexture>>>,
    texture_cache: TextureCache<Retained<ProtocolObject<dyn MTLTexture>>>,
    window_glass_targets: HashMap<WindowId, WindowGlassTargets>,
}

impl Resources {
    fn ensure_window_glass_targets(
        &mut self,
        window_id: WindowId,
        device: &ProtocolObject<dyn MTLDevice>,
        width: usize,
        height: usize,
    ) -> bool {
        if width == 0
            || height == 0
            || width > MAX_OFFSCREEN_TEXTURE_DIM
            || height > MAX_OFFSCREEN_TEXTURE_DIM
        {
            self.window_glass_targets.remove(&window_id);
            return false;
        }
        let needs_recreate = self
            .window_glass_targets
            .get(&window_id)
            .is_none_or(|t| t.width != width || t.height != height);
        if needs_recreate {
            let Some(targets) =
                WindowGlassTargets::try_new(device, self.color_pixel_format, width, height)
            else {
                self.window_glass_targets.remove(&window_id);
                return false;
            };
            self.window_glass_targets.insert(window_id, targets);
        } else if let Some(targets) = self.window_glass_targets.get_mut(&window_id) {
            targets.idle_frames = 0;
        }
        true
    }

    fn release_stale_glass_targets(&mut self, window_id: WindowId) {
        if let Some(targets) = self.window_glass_targets.get_mut(&window_id) {
            targets.idle_frames = targets.idle_frames.saturating_add(1);
            if targets.idle_frames >= GLASS_TARGETS_IDLE_FRAME_LIMIT {
                self.window_glass_targets.remove(&window_id);
            }
        }
    }
}

/// A structure that manages rendering scenes using a particular hardware
/// device.
pub struct Renderer {
    resources: Resources,
    command_queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
}

impl Renderer {
    pub fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        color_pixel_format: MTLPixelFormat,
        glyph_config: rendering::GlyphConfig,
    ) -> Self {
        let library = if cfg!(feature = "enable-metal-frame-capture") {
            let temp_lib_path = std::env::temp_dir().join("shaders.metallib");
            WRITE_LIB_TO_FILE.call_once(|| {
                let mut file = File::create(&temp_lib_path).unwrap();
                file.write_all(METAL_LIB_BYTES).unwrap();
            });
            let path = NSString::from_str(temp_lib_path.to_str().unwrap());
            // `newLibraryWithURL:` is the non-deprecated replacement, but we
            // load the shader library from a file path here.
            #[allow(deprecated)]
            let library = device.newLibraryWithFile_error(&path).unwrap();
            library
        } else {
            let data = DispatchData::from_static_bytes(METAL_LIB_BYTES);
            device.newLibraryWithData_error(&data).unwrap()
        };

        let rect_vertex_shader = library
            .newFunctionWithName(&NSString::from_str("rect_vertex_shader"))
            .unwrap();
        let rect_fragment_shader = library
            .newFunctionWithName(&NSString::from_str("rect_fragment_shader"))
            .unwrap();
        let rect_pipeline = Self::create_pipeline(
            "Rects",
            color_pixel_format,
            &rect_vertex_shader,
            &rect_fragment_shader,
        );
        let draw_rects_pipeline_state = device
            .newRenderPipelineStateWithDescriptor_error(&rect_pipeline)
            .unwrap();

        let image_fragment_shader = library
            .newFunctionWithName(&NSString::from_str("image_fragment_shader"))
            .unwrap();
        let image_pipeline = Self::create_pipeline(
            "Images",
            color_pixel_format,
            &rect_vertex_shader,
            &image_fragment_shader,
        );
        let draw_images_pipeline_state = device
            .newRenderPipelineStateWithDescriptor_error(&image_pipeline)
            .unwrap();

        let glyph_vertex_shader = library
            .newFunctionWithName(&NSString::from_str("glyph_vertex_shader"))
            .unwrap();
        let glyph_fragment_shader = library
            .newFunctionWithName(&NSString::from_str("glyph_fragment_shader"))
            .unwrap();
        let glyph_pipeline = Self::create_pipeline(
            "Glyphs",
            color_pixel_format,
            &glyph_vertex_shader,
            &glyph_fragment_shader,
        );
        let draw_glyphs_pipeline_state = device
            .newRenderPipelineStateWithDescriptor_error(&glyph_pipeline)
            .unwrap();

        let liquid_glass_vertex_shader = library
            .newFunctionWithName(&NSString::from_str("liquid_glass_vertex_shader"))
            .unwrap();
        let liquid_glass_fragment_shader = library
            .newFunctionWithName(&NSString::from_str("liquid_glass_fragment_shader"))
            .unwrap();
        let liquid_glass_pipeline = Self::create_opaque_pipeline(
            "LiquidGlass",
            color_pixel_format,
            &liquid_glass_vertex_shader,
            &liquid_glass_fragment_shader,
        );
        let draw_liquid_glass_pipeline_state = device
            .newRenderPipelineStateWithDescriptor_error(&liquid_glass_pipeline)
            .unwrap();

        let specular_rim_vertex_shader = library
            .newFunctionWithName(&NSString::from_str("specular_rim_vertex_shader"))
            .unwrap();
        let specular_rim_fragment_shader = library
            .newFunctionWithName(&NSString::from_str("specular_rim_fragment_shader"))
            .unwrap();
        let specular_rim_pipeline = Self::create_pipeline(
            "SpecularRim",
            color_pixel_format,
            &specular_rim_vertex_shader,
            &specular_rim_fragment_shader,
        );
        let draw_specular_rim_pipeline_state = device
            .newRenderPipelineStateWithDescriptor_error(&specular_rim_pipeline)
            .unwrap();

        let fullscreen_quad_vertex_shader = library
            .newFunctionWithName(&NSString::from_str("fullscreen_quad_vertex_shader"))
            .unwrap();
        let kawase_blur_fragment_shader = library
            .newFunctionWithName(&NSString::from_str("kawase_blur_fragment_shader"))
            .unwrap();
        let kawase_blur_pipeline = Self::create_opaque_pipeline(
            "KawaseBlur",
            color_pixel_format,
            &fullscreen_quad_vertex_shader,
            &kawase_blur_fragment_shader,
        );
        let kawase_blur_pipeline_state = device
            .newRenderPipelineStateWithDescriptor_error(&kawase_blur_pipeline)
            .unwrap();

        let present_texture_fragment_shader = library
            .newFunctionWithName(&NSString::from_str("present_texture_fragment_shader"))
            .unwrap();
        let present_texture_pipeline = Self::create_opaque_pipeline(
            "PresentTexture",
            color_pixel_format,
            &fullscreen_quad_vertex_shader,
            &present_texture_fragment_shader,
        );
        let present_texture_pipeline_state = device
            .newRenderPipelineStateWithDescriptor_error(&present_texture_pipeline)
            .unwrap();

        let quad_vertices = new_metal_buffer(
            device,
            &[
                shader::Vector2F::new(0., 0.),
                shader::Vector2F::new(1., 0.),
                shader::Vector2F::new(0., 1.),
                shader::Vector2F::new(1., 1.),
            ],
            MTLResourceOptions::StorageModeManaged,
        );

        let quad_indices = new_metal_buffer(
            device,
            &[0_u16, 1, 2, 2, 3, 1],
            MTLResourceOptions::StorageModeManaged,
        );

        let glyph_cache = GlyphCache::new(glyph_config);

        Self {
            resources: Resources {
                color_pixel_format,
                draw_rects_pipeline_state,
                draw_images_pipeline_state,
                draw_glyphs_pipeline_state,
                draw_liquid_glass_pipeline_state,
                draw_specular_rim_pipeline_state,
                kawase_blur_pipeline_state,
                present_texture_pipeline_state,
                quad_vertices,
                quad_indices,
                glyph_cache,
                texture_cache: TextureCache::new(),
                window_glass_targets: HashMap::new(),
            },
            command_queue: device
                .newCommandQueue()
                .expect("device should always vend a command queue"),
        }
    }

    fn create_opaque_pipeline(
        label: &str,
        color_pixel_format: MTLPixelFormat,
        vertex_shader: &ProtocolObject<dyn MTLFunction>,
        fragment_shader: &ProtocolObject<dyn MTLFunction>,
    ) -> Retained<MTLRenderPipelineDescriptor> {
        let pipeline = MTLRenderPipelineDescriptor::new();
        pipeline.setLabel(Some(&NSString::from_str(label)));
        pipeline.setVertexFunction(Some(vertex_shader));
        pipeline.setFragmentFunction(Some(fragment_shader));

        // SAFETY: index 0 is always a valid color attachment slot for a render pipeline.
        let attachment = unsafe { pipeline.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setPixelFormat(color_pixel_format);
        attachment.setBlendingEnabled(false);

        pipeline
    }

    fn create_pipeline(
        label: &str,
        color_pixel_format: MTLPixelFormat,
        vertex_shader: &ProtocolObject<dyn MTLFunction>,
        fragment_shader: &ProtocolObject<dyn MTLFunction>,
    ) -> Retained<MTLRenderPipelineDescriptor> {
        let pipeline = MTLRenderPipelineDescriptor::new();
        pipeline.setLabel(Some(&NSString::from_str(label)));
        pipeline.setVertexFunction(Some(vertex_shader));
        pipeline.setFragmentFunction(Some(fragment_shader));

        // SAFETY: index 0 is always a valid color attachment slot for a render pipeline.
        let attachment = unsafe { pipeline.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setPixelFormat(color_pixel_format);
        attachment.setBlendingEnabled(true);
        attachment.setRgbBlendOperation(MTLBlendOperation::Add);
        attachment.setAlphaBlendOperation(MTLBlendOperation::Add);
        attachment.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
        attachment.setSourceAlphaBlendFactor(MTLBlendFactor::One);
        attachment.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        attachment.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);

        pipeline
    }

    pub fn release_window_resources(&mut self, window_id: WindowId) {
        self.resources.window_glass_targets.remove(&window_id);
    }

    fn render(
        &mut self,
        window_id: WindowId,
        scene: &Scene,
        ctx: &MetalDrawContext,
        should_capture: bool,
        presents_with_transaction: bool,
    ) -> Option<CapturedFrame> {
        self.resources
            .glyph_cache
            .update_config(&scene.rendering_config().glyphs);

        let width = ctx.drawable_size.x().round() as usize;
        let height = ctx.drawable_size.y().round() as usize;
        let use_glass_offscreen = scene.has_backdrop_glass()
            && self
                .resources
                .ensure_window_glass_targets(window_id, ctx.device, width, height);

        if !use_glass_offscreen {
            self.resources.release_stale_glass_targets(window_id);
            let render_pass = RenderPass::new(&self.command_queue, ctx.drawable);
            let mut frame = Frame::new_direct(
                window_id,
                scene,
                &render_pass.encoder,
                &mut self.resources,
                ctx,
            );
            frame.draw();
            drop(frame);

            return render_pass.finish_with_capture(
                ctx.drawable_size,
                should_capture,
                presents_with_transaction,
            );
        }

        let command_buffer = self
            .command_queue
            .commandBuffer()
            .expect("command queue should always vend a command buffer");

        {
            let mut frame =
                Frame::new_offscreen(window_id, scene, &command_buffer, &mut self.resources, ctx);
            frame.draw();
            frame.finish_offscreen();
        }

        // Present the offscreen `scene_texture` to the drawable using a single fullscreen quad so
        // `CAMetalLayer.framebufferOnly` stays valid.
        let present_desc =
            RenderPass::create_texture_descriptor(&ctx.drawable.texture(), MTLLoadAction::Clear);
        let present_encoder = command_buffer
            .renderCommandEncoderWithDescriptor(&present_desc)
            .expect("command buffer should vend present encoder");
        present_encoder.setViewport(MTLViewport {
            originX: 0.0,
            originY: 0.0,
            width: ctx.drawable_size.x() as f64,
            height: ctx.drawable_size.y() as f64,
            znear: 0.0,
            zfar: 1.0,
        });
        present_encoder.setRenderPipelineState(&self.resources.present_texture_pipeline_state);
        let scene_texture = &self
            .resources
            .window_glass_targets
            .get(&window_id)
            .expect("window glass targets initialized")
            .scene_texture;
        // SAFETY: vertex/index buffers and scene texture outlive this encoded draw call.
        unsafe {
            present_encoder.setVertexBuffer_offset_atIndex(
                Some(&self.resources.quad_vertices),
                0,
                0,
            );
            present_encoder.setFragmentTexture_atIndex(Some(&**scene_texture), 0);
            present_encoder
                .drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount(
                    MTLPrimitiveType::Triangle,
                    6,
                    MTLIndexType::UInt16,
                    &self.resources.quad_indices,
                    0,
                    1,
                );
        }
        present_encoder.endEncoding();

        if !should_capture && !presents_with_transaction {
            command_buffer.presentDrawable(ProtocolObject::from_ref(ctx.drawable));
            command_buffer.commit();
            return None;
        }

        command_buffer.commit();
        command_buffer.waitUntilCompleted();

        let capture = if should_capture {
            let texture = ctx.drawable.texture();
            capture_frame(&texture, ctx.drawable_size)
        } else {
            None
        };

        ctx.drawable.present();
        capture
    }
}

enum EncoderTarget<'a> {
    Direct(&'a ProtocolObject<dyn MTLRenderCommandEncoder>),
    Offscreen {
        command_buffer: &'a ProtocolObject<dyn MTLCommandBuffer>,
        encoder: Option<Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>>,
    },
}

impl<'a> EncoderTarget<'a> {
    fn encoder(&self) -> &ProtocolObject<dyn MTLRenderCommandEncoder> {
        match self {
            Self::Direct(enc) => enc,
            Self::Offscreen { encoder, .. } => encoder
                .as_deref()
                .expect("offscreen render encoder should be active"),
        }
    }
}

struct CapturedBackdrop {
    roi: PixelRoi,
    blur_radius: f32,
    mapping: RoiUvMapping,
    dirty_rects: Vec<RectF>,
}

/// A struct that manages rendering a single frame: the encoding of a scene into
/// a set of GPU draw calls to rasterize the scene description into a bitmap
/// image.
pub struct Frame<'a> {
    window_id: WindowId,
    scene: &'a Scene,
    target: EncoderTarget<'a>,
    current_scissor: MTLScissorRect,
    resources: &'a mut Resources,
    ctx: &'a MetalDrawContext<'a>,
    captured_backdrop: Option<CapturedBackdrop>,
}

impl<'a> Frame<'a> {
    fn new_direct(
        window_id: WindowId,
        scene: &'a Scene,
        command_encoder: &'a ProtocolObject<dyn MTLRenderCommandEncoder>,
        resources: &'a mut Resources,
        ctx: &'a MetalDrawContext<'a>,
    ) -> Self {
        Self {
            window_id,
            scene,
            target: EncoderTarget::Direct(command_encoder),
            current_scissor: MTLScissorRect {
                x: 0,
                y: 0,
                width: ctx.drawable_size.x() as usize,
                height: ctx.drawable_size.y() as usize,
            },
            resources,
            ctx,
            captured_backdrop: None,
        }
    }

    fn new_offscreen(
        window_id: WindowId,
        scene: &'a Scene,
        command_buffer: &'a ProtocolObject<dyn MTLCommandBuffer>,
        resources: &'a mut Resources,
        ctx: &'a MetalDrawContext<'a>,
    ) -> Self {
        let scene_texture = &resources
            .window_glass_targets
            .get(&window_id)
            .expect("window glass targets initialized")
            .scene_texture;
        let desc = RenderPass::create_texture_descriptor(scene_texture, MTLLoadAction::Clear);
        let encoder = command_buffer
            .renderCommandEncoderWithDescriptor(&desc)
            .expect("command buffer should vend offscreen encoder");
        Self {
            window_id,
            scene,
            target: EncoderTarget::Offscreen {
                command_buffer,
                encoder: Some(encoder),
            },
            current_scissor: MTLScissorRect {
                x: 0,
                y: 0,
                width: ctx.drawable_size.x() as usize,
                height: ctx.drawable_size.y() as usize,
            },
            resources,
            ctx,
            captured_backdrop: None,
        }
    }

    fn encoder(&self) -> &ProtocolObject<dyn MTLRenderCommandEncoder> {
        self.target.encoder()
    }

    fn finish_offscreen(mut self) {
        if let EncoderTarget::Offscreen { encoder, .. } = &mut self.target
            && let Some(enc) = encoder.take()
        {
            enc.endEncoding();
        }
    }

    fn apply_viewport_and_scissor(&self) {
        let enc = self.encoder();
        enc.setViewport(MTLViewport {
            originX: 0.0,
            originY: 0.0,
            width: self.ctx.drawable_size.x() as f64,
            height: self.ctx.drawable_size.y() as f64,
            znear: 0.0,
            zfar: 1.0,
        });
        enc.setScissorRect(self.current_scissor);
    }

    fn record_dirty_rect(&mut self, rect: RectF) {
        if let Some(captured) = &mut self.captured_backdrop {
            captured.dirty_rects.push(rect);
        }
    }

    fn glass_pad_px(&self, glass: BackdropGlass) -> (f32, isize) {
        let scale_factor = self.scene.scale_factor();
        let blur_scale = ((glass.blur_radius * scale_factor) / 24.0).clamp(0.45, 2.25);
        let pad_px = (glass.refraction_strength * scale_factor + 16.0 * blur_scale + 4.0)
            .ceil()
            .max(8.0) as isize;
        (blur_scale, pad_px)
    }

    /// Merges padded ROIs for nearby disjoint `BackdropGlass` rects with matching blur radius
    /// ahead in the scene so stacked toasts and sibling glass panels share a single ROI blit and
    /// 4-pass blur instead of emitting 5 encoders per overlay.
    fn compute_merged_glass_roi(
        &self,
        start_layer_idx: usize,
        start_rect_idx: usize,
        glass: BackdropGlass,
        first_bounds: RectF,
        max_w: usize,
        max_h: usize,
    ) -> Option<PixelRoi> {
        let (_, pad_px) = self.glass_pad_px(glass);
        let mut merged_roi = PixelRoi::from_bounds_padded(first_bounds, pad_px, max_w, max_h)?;
        let mut area_sum = merged_roi.area();
        let mut merged_bounds = vec![first_bounds];
        let scale_factor = self.scene.scale_factor();

        for (layer_idx, layer) in self.scene.layers().enumerate().skip(start_layer_idx) {
            let rect_start = if layer_idx == start_layer_idx {
                start_rect_idx + 1
            } else {
                0
            };
            for rect in &layer.rects[rect_start..] {
                let Some(other_glass) = rect.backdrop_glass else {
                    continue;
                };
                if (other_glass.blur_radius - glass.blur_radius).abs() > 0.5 {
                    continue;
                }
                let other_bounds = rect.bounds * scale_factor;
                if merged_bounds.iter().any(|b| b.intersects(other_bounds)) {
                    continue;
                }
                let (_, other_pad) = self.glass_pad_px(other_glass);
                let Some(other_roi) =
                    PixelRoi::from_bounds_padded(other_bounds, other_pad, max_w, max_h)
                else {
                    continue;
                };
                let candidate = merged_roi.union(other_roi);
                let new_area_sum = area_sum.saturating_add(other_roi.area());
                if candidate.area() <= new_area_sum.saturating_mul(3) / 2 {
                    merged_roi = candidate;
                    area_sum = new_area_sum;
                    merged_bounds.push(other_bounds);
                }
            }
        }

        Some(merged_roi)
    }

    fn ensure_backdrop_for_glass(
        &mut self,
        layer_idx: usize,
        rect_idx: usize,
        glass: BackdropGlass,
        bounds: RectF,
    ) -> Option<RoiUvMapping> {
        let EncoderTarget::Offscreen { .. } = &self.target else {
            return None;
        };

        let (max_w, max_h) = {
            let targets = self.resources.window_glass_targets.get(&self.window_id)?;
            (targets.width, targets.height)
        };
        let (blur_scale, pad_px) = self.glass_pad_px(glass);
        let needed_roi = PixelRoi::from_bounds_padded(bounds, pad_px, max_w, max_h)?;

        if let Some(captured) = &self.captured_backdrop
            && (captured.blur_radius - glass.blur_radius).abs() <= 0.5
            && captured.roi.contains(needed_roi)
            && !captured
                .dirty_rects
                .iter()
                .any(|dirty| dirty.intersects(bounds))
        {
            return Some(captured.mapping);
        }

        let roi = self
            .compute_merged_glass_roi(layer_idx, rect_idx, glass, bounds, max_w, max_h)
            .unwrap_or(needed_roi);
        self.capture_and_blur_backdrop(roi, glass.blur_radius, blur_scale)
    }

    fn capture_and_blur_backdrop(
        &mut self,
        roi: PixelRoi,
        blur_radius: f32,
        blur_scale: f32,
    ) -> Option<RoiUvMapping> {
        let EncoderTarget::Offscreen {
            command_buffer,
            encoder,
        } = &mut self.target
        else {
            return None;
        };

        let pixel_format = self.resources.color_pixel_format;
        let targets = self
            .resources
            .window_glass_targets
            .get_mut(&self.window_id)?;
        let roi_w = roi.width();
        let roi_h = roi.height();
        let (cap_w, cap_h, blur_cap_w, blur_cap_h) = {
            let bufs = targets.ensure_roi_buffers(self.ctx.device, pixel_format, roi_w, roi_h)?;
            (bufs.cap_w, bufs.cap_h, bufs.blur_cap_w, bufs.blur_cap_h)
        };

        if let Some(enc) = encoder.take() {
            enc.endEncoding();
        }

        let targets = self
            .resources
            .window_glass_targets
            .get(&self.window_id)
            .expect("window glass targets initialized");
        let bufs = targets
            .roi_buffers
            .as_ref()
            .expect("ROI glass buffers initialized");

        // Blit only the padded ROI from `scene_texture` into `(0, 0)` of the ROI-sized
        // `backdrop_texture`, avoiding full-window backdrop allocation and copy bandwidth.
        let blit = command_buffer
            .blitCommandEncoder()
            .expect("command buffer should vend blit encoder");
        let src_origin = MTLOrigin {
            x: roi.x0,
            y: roi.y0,
            z: 0,
        };
        let dst_origin = MTLOrigin { x: 0, y: 0, z: 0 };
        let region_size = MTLSize {
            width: roi_w,
            height: roi_h,
            depth: 1,
        };
        // SAFETY: source and destination textures share pixel format, `src_origin + region_size`
        // fits inside `scene_texture`, and `region_size` fits inside `backdrop_texture`.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                &targets.scene_texture,
                0,
                0,
                src_origin,
                region_size,
                &bufs.backdrop_texture,
                0,
                0,
                dst_origin,
            );
        }
        blit.endEncoding();

        // 4-pass Dual-Kawase blur into ceil-divided half-resolution ROI textures with explicit
        // source UV scale & clamp bounds so odd dimensions never stretch or bleed stale texels.
        let blur_w = roi_w.div_ceil(2);
        let blur_h = roi_h.div_ceil(2);
        let blur_viewport = MTLViewport {
            originX: 0.0,
            originY: 0.0,
            width: blur_w as f64,
            height: blur_h as f64,
            znear: 0.0,
            zfar: 1.0,
        };
        let blur_scissor = MTLScissorRect {
            x: 0,
            y: 0,
            width: blur_w,
            height: blur_h,
        };

        let cap_w_f = cap_w as f32;
        let cap_h_f = cap_h as f32;
        let blur_cap_w_f = blur_cap_w as f32;
        let blur_cap_h_f = blur_cap_h as f32;

        let pass0_uniforms = shader::BlurUniforms::new(
            vec2f(2.0 / cap_w_f, 2.0 / cap_h_f).into(),
            vec2f(roi_w as f32 / cap_w_f, roi_h as f32 / cap_h_f).into(),
            vec2f(0.5 / cap_w_f, 0.5 / cap_h_f).into(),
            vec2f(
                (roi_w as f32 - 0.5).max(0.5) / cap_w_f,
                (roi_h as f32 - 0.5).max(0.5) / cap_h_f,
            )
            .into(),
            0.75 * blur_scale,
        );
        let half_texel = vec2f(1.0 / blur_cap_w_f, 1.0 / blur_cap_h_f);
        let half_scale = vec2f(blur_w as f32 / blur_cap_w_f, blur_h as f32 / blur_cap_h_f);
        let half_uv_min = vec2f(0.5 / blur_cap_w_f, 0.5 / blur_cap_h_f);
        let half_uv_max = vec2f(
            (blur_w as f32 - 0.5).max(0.5) / blur_cap_w_f,
            (blur_h as f32 - 0.5).max(0.5) / blur_cap_h_f,
        );

        let passes = [
            (
                &*bufs.backdrop_texture,
                &*bufs.blur_ping_texture,
                pass0_uniforms,
            ),
            (
                &*bufs.blur_ping_texture,
                &*bufs.blur_pong_texture,
                shader::BlurUniforms::new(
                    half_texel.into(),
                    half_scale.into(),
                    half_uv_min.into(),
                    half_uv_max.into(),
                    1.50 * blur_scale,
                ),
            ),
            (
                &*bufs.blur_pong_texture,
                &*bufs.blur_ping_texture,
                shader::BlurUniforms::new(
                    half_texel.into(),
                    half_scale.into(),
                    half_uv_min.into(),
                    half_uv_max.into(),
                    2.25 * blur_scale,
                ),
            ),
            (
                &*bufs.blur_ping_texture,
                &*bufs.blur_pong_texture,
                shader::BlurUniforms::new(
                    half_texel.into(),
                    half_scale.into(),
                    half_uv_min.into(),
                    half_uv_max.into(),
                    3.00 * blur_scale,
                ),
            ),
        ];

        for (src_tex, dst_tex, blur_uniforms) in passes {
            let desc = RenderPass::create_texture_descriptor(dst_tex, MTLLoadAction::DontCare);
            let blur_enc = command_buffer
                .renderCommandEncoderWithDescriptor(&desc)
                .expect("command buffer should vend blur encoder");
            blur_enc.setViewport(blur_viewport);
            blur_enc.setScissorRect(blur_scissor);
            blur_enc.setRenderPipelineState(&self.resources.kawase_blur_pipeline_state);

            let blur_ptr = NonNull::from(&blur_uniforms).cast::<c_void>();
            let blur_len = mem::size_of::<shader::BlurUniforms>();
            // SAFETY: vertex/index buffers, source texture, and stack uniforms outlive draw call.
            unsafe {
                blur_enc.setVertexBuffer_offset_atIndex(Some(&self.resources.quad_vertices), 0, 0);
                blur_enc.setFragmentTexture_atIndex(Some(src_tex), 0);
                blur_enc.setFragmentBytes_length_atIndex(blur_ptr, blur_len, 0);
                blur_enc
                    .drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount(
                        MTLPrimitiveType::Triangle,
                        6,
                        MTLIndexType::UInt16,
                        &self.resources.quad_indices,
                        0,
                        1,
                    );
            }
            blur_enc.endEncoding();
        }

        // Resume rendering into `scene_texture`, preserving previously rendered content.
        let resume_desc =
            RenderPass::create_texture_descriptor(&targets.scene_texture, MTLLoadAction::Load);
        let resumed = command_buffer
            .renderCommandEncoderWithDescriptor(&resume_desc)
            .expect("command buffer should vend resumed scene encoder");
        *encoder = Some(resumed);
        self.apply_viewport_and_scissor();

        let mapping = RoiUvMapping::new(roi, cap_w, cap_h, blur_cap_w, blur_cap_h);
        self.captured_backdrop = Some(CapturedBackdrop {
            roi,
            blur_radius,
            mapping,
            dirty_rects: Vec::new(),
        });
        Some(mapping)
    }

    fn draw(&mut self) {
        self.apply_viewport_and_scissor();

        for (layer_idx, layer) in self.scene.layers().enumerate() {
            if let Some(bounds) = layer.clip_bounds {
                // Make sure the scissor rect doesn't extend beyond the boundaries
                // of the window, as required by the Metal API.
                // API docs: https://developer.apple.com/documentation/metal/mtlrendercommandencoder/1515583-setscissorrect?language=objc
                // Scissor test background reading: https://developer.mozilla.org/en-US/docs/Web/API/WebGL_API/By_example/Basic_scissoring
                let device_bounds = RectF::new(Vector2F::zero(), self.ctx.drawable_size);
                let bounds = (bounds * self.scene.scale_factor()).intersection(device_bounds);
                if let Some(intersection) = bounds {
                    self.current_scissor = MTLScissorRect {
                        x: intersection.origin_x().round() as usize,
                        y: intersection.origin_y().round() as usize,
                        width: intersection.width().round() as usize,
                        height: intersection.height().round() as usize,
                    };
                    self.encoder().setScissorRect(self.current_scissor);
                } else {
                    // The layer's clip bounds don't intersect the window bounds
                    // at all; we can skip drawing anything in this layer.
                    continue;
                }
            } else {
                self.current_scissor = MTLScissorRect {
                    x: 0_usize,
                    y: 0_usize,
                    width: self.ctx.drawable_size.x() as usize,
                    height: self.ctx.drawable_size.y() as usize,
                };
                self.encoder().setScissorRect(self.current_scissor);
            }
            self.draw_rects(layer_idx, layer);
            self.draw_images(layer);
            self.draw_glyphs(layer);
        }
    }

    // Utility function to render image or icon in Metal.
    fn render_image_or_icon(&mut self, image: Option<&Image>, icon: Option<&Icon>) {
        let opacity;
        let bounds;
        let asset;
        let is_icon;
        let icon_color;
        let ui_corner_radius;

        if let Some(to_render) = image {
            opacity = to_render.opacity;
            bounds = to_render.bounds;
            asset = &to_render.asset;
            is_icon = false;
            icon_color = ColorF::new(0.0, 0.0, 0.0, opacity).into();
            ui_corner_radius = to_render.corner_radius;
        } else {
            let to_render = icon.unwrap();
            opacity = to_render.opacity;
            bounds = to_render.bounds;
            asset = &to_render.asset;
            is_icon = true;
            icon_color = to_render.color.to_f32().into();
            ui_corner_radius = CornerRadius::default();
        }

        let mut per_rect_uniforms = Vec::new();
        let scale_factor = self.scene.scale_factor();
        let bounds = bounds * scale_factor;
        self.record_dirty_rect(bounds);
        let min_dimension = f32::min(bounds.height(), bounds.width());
        let corner_radius = crate::rendering::CornerRadius::from_ui_corner_radius(
            ui_corner_radius,
            scale_factor,
            min_dimension,
        );
        per_rect_uniforms.push(shader::PerRectUniforms::new(
            bounds.origin().into(),
            bounds.size().into(),
            corner_radius,
            0.,
            0.,
            0.,
            0.,
            vec2f(0.0, 0.0).into(),
            vec2f(1.0, 0.0).into(),
            ColorF::new(0.0, 0.0, 0.0, opacity).into(),
            ColorF::new(0.0, 0.0, 0.0, opacity).into(),
            vec2f(0.0, 0.0).into(),
            vec2f(1.0, 0.0).into(),
            ColorU::transparent_black().to_f32().into(),
            ColorU::transparent_black().to_f32().into(),
            is_icon,
            icon_color,
            Vector2F::zero().into(),
            ColorU::transparent_black().to_f32().into(),
            0_f32,
            0_f32,
            0.,
            vec2f(0.0, 0.0).into(),
        ));
        let per_rect_uniforms_buffer = new_metal_buffer(
            self.ctx.device,
            &per_rect_uniforms,
            MTLResourceOptions::StorageModeManaged,
        );

        let uniforms = shader::Uniforms::new(self.ctx.drawable_size.into());
        let uniforms_ptr = NonNull::from(&uniforms).cast::<c_void>();
        let uniforms_len = mem::size_of::<shader::Uniforms>();

        // SAFETY: the per-rect uniform buffer and `uniforms` value outlive this encoded draw
        // call, and the bound buffer/byte sizes and indices match the shader bindings.
        unsafe {
            let encoder = self.encoder();
            encoder.setVertexBuffer_offset_atIndex(Some(&per_rect_uniforms_buffer), 0, 1);
            encoder.setVertexBytes_length_atIndex(uniforms_ptr, uniforms_len, 2);
            encoder.setFragmentBytes_length_atIndex(uniforms_ptr, uniforms_len, 0);
        }

        let (_, texture) = self
            .resources
            .texture_cache
            .get_or_insert_by_asset(asset, |asset| {
                let width = asset.size().x() as usize;
                let height = asset.size().y() as usize;

                let texture_descriptor = MTLTextureDescriptor::new();
                texture_descriptor.setPixelFormat(MTLPixelFormat::RGBA8Unorm);
                // SAFETY: width/height come from a decoded asset and are within Metal limits.
                unsafe {
                    texture_descriptor.setWidth(width);
                    texture_descriptor.setHeight(height);
                }
                let texture = self
                    .ctx
                    .device
                    .newTextureWithDescriptor(&texture_descriptor)
                    .expect("device should create an RGBA8 texture");
                let region = MTLRegion {
                    origin: MTLOrigin { x: 0, y: 0, z: 0 },
                    size: MTLSize {
                        width,
                        height,
                        depth: 1,
                    },
                };

                let bytes_per_row: usize = 4 * width;
                // SAFETY: rgba_bytes holds width*height*4 bytes laid out to match the region
                // and row stride.
                unsafe {
                    texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                        region,
                        0,
                        NonNull::new(asset.rgba_bytes().as_ptr() as *mut c_void)
                            .expect("asset rgba bytes pointer is non-null"),
                        bytes_per_row,
                    );
                }

                texture
            });

        // SAFETY: the bound texture and quad index buffer outlive this encoded draw call.
        unsafe {
            let encoder = self.target.encoder();
            encoder.setFragmentTexture_atIndex(Some(&**texture), 0);

            encoder
                .drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount(
                    MTLPrimitiveType::Triangle,
                    6,
                    MTLIndexType::UInt16,
                    &self.resources.quad_indices,
                    0,
                    per_rect_uniforms.len(),
                );
        }
    }

    fn draw_images(&mut self, layer: &Layer) {
        if layer.images.is_empty() && layer.icons.is_empty() {
            // It's a mac assertion error to create an empty metal buffer, so exit early
            return;
        }

        let encoder = self.encoder();
        encoder.setRenderPipelineState(&self.resources.draw_images_pipeline_state);
        // SAFETY: index 0 binds the shared quad vertex buffer, which outlives the draw calls.
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(&self.resources.quad_vertices), 0, 0);
        }

        for image in &layer.images {
            self.render_image_or_icon(Some(image), None);
        }

        // Another iteration for rendering icons.
        for icon in &layer.icons {
            self.render_image_or_icon(None, Some(icon));
        }
    }

    fn flush_rect_batch(&self, per_rect_uniforms: &mut Vec<shader::PerRectUniforms>) {
        if per_rect_uniforms.is_empty() {
            return;
        }

        let per_rect_uniforms_buffer = new_metal_buffer(
            self.ctx.device,
            per_rect_uniforms,
            MTLResourceOptions::StorageModeManaged,
        );

        let uniforms = shader::Uniforms::new(self.ctx.drawable_size.into());
        let uniforms_ptr = NonNull::from(&uniforms).cast::<c_void>();
        let uniforms_len = mem::size_of::<shader::Uniforms>();

        let encoder = self.encoder();
        encoder.setRenderPipelineState(&self.resources.draw_rects_pipeline_state);
        // SAFETY: the vertex/index buffers, per-rect uniform buffer, and `uniforms` value outlive
        // this encoded draw call, and the bound buffer/byte sizes and indices match the shaders.
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(&self.resources.quad_vertices), 0, 0);
            encoder.setVertexBuffer_offset_atIndex(Some(&per_rect_uniforms_buffer), 0, 1);
            encoder.setVertexBytes_length_atIndex(uniforms_ptr, uniforms_len, 2);
            encoder.setFragmentBytes_length_atIndex(uniforms_ptr, uniforms_len, 0);

            encoder
                .drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount(
                    MTLPrimitiveType::Triangle,
                    6,
                    MTLIndexType::UInt16,
                    &self.resources.quad_indices,
                    0,
                    per_rect_uniforms.len(),
                );
        }
        per_rect_uniforms.clear();
    }

    fn flush_specular_rim_batch(&self, per_rim_uniforms: &mut Vec<shader::PerSpecularRimUniforms>) {
        if per_rim_uniforms.is_empty() {
            return;
        }

        let byte_len = mem::size_of_val(per_rim_uniforms.as_slice());
        let uniforms = shader::Uniforms::new(self.ctx.drawable_size.into());
        let uniforms_ptr = NonNull::from(&uniforms).cast::<c_void>();
        let uniforms_len = mem::size_of::<shader::Uniforms>();

        let encoder = self.encoder();
        encoder.setRenderPipelineState(&self.resources.draw_specular_rim_pipeline_state);
        // SAFETY: uniform bytes/buffers outlive this encoded instanced draw call; the vertex
        // shader generates a 4-strip hollow perimeter mesh (24 vertices = 8 triangles) per rect.
        unsafe {
            let _fallback_buffer = if byte_len <= MAX_INLINE_METAL_BYTES {
                encoder.setVertexBytes_length_atIndex(
                    NonNull::new(per_rim_uniforms.as_ptr() as *mut c_void)
                        .expect("non-empty specular rim slice pointer is non-null"),
                    byte_len,
                    0,
                );
                None
            } else {
                let buf = new_metal_buffer(
                    self.ctx.device,
                    per_rim_uniforms,
                    MTLResourceOptions::StorageModeShared,
                );
                encoder.setVertexBuffer_offset_atIndex(Some(&buf), 0, 0);
                Some(buf)
            };
            encoder.setVertexBytes_length_atIndex(uniforms_ptr, uniforms_len, 1);

            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::Triangle,
                0,
                24,
                per_rim_uniforms.len(),
            );
        }
        per_rim_uniforms.clear();
    }

    fn push_specular_rim_uniform(
        per_rim_uniforms: &mut Vec<shader::PerSpecularRimUniforms>,
        bounds: RectF,
        corner_radius: crate::rendering::CornerRadius,
        rim: SpecularRim,
        scale_factor: f32,
    ) {
        per_rim_uniforms.push(shader::PerSpecularRimUniforms::new(
            bounds.origin().into(),
            bounds.size().into(),
            corner_radius,
            rim.highlight_color.to_f32().into(),
            rim.outer_hairline_color.to_f32().into(),
            rim.rim_width * scale_factor,
            rim.intensity,
            rim.corner_boost,
            rim.hairline_width * scale_factor,
        ));
    }

    fn flush_liquid_glass_batch(
        &mut self,
        per_glass_uniforms: &mut Vec<shader::PerGlassRectUniforms>,
    ) {
        if per_glass_uniforms.is_empty() {
            return;
        }

        let Some(bufs) = self
            .resources
            .window_glass_targets
            .get(&self.window_id)
            .and_then(|t| t.roi_buffers.as_ref())
        else {
            per_glass_uniforms.clear();
            return;
        };

        let byte_len = mem::size_of_val(per_glass_uniforms.as_slice());
        let uniforms = shader::Uniforms::new(self.ctx.drawable_size.into());
        let uniforms_ptr = NonNull::from(&uniforms).cast::<c_void>();
        let uniforms_len = mem::size_of::<shader::Uniforms>();

        let encoder = self.encoder();
        encoder.setRenderPipelineState(&self.resources.draw_liquid_glass_pipeline_state);
        // SAFETY: vertex/index buffers, inline uniforms, and glass textures outlive the draw call.
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(&self.resources.quad_vertices), 0, 0);
            let _fallback_buffer = if byte_len <= MAX_INLINE_METAL_BYTES {
                encoder.setVertexBytes_length_atIndex(
                    NonNull::new(per_glass_uniforms.as_ptr() as *mut c_void)
                        .expect("non-empty glass slice pointer is non-null"),
                    byte_len,
                    1,
                );
                None
            } else {
                let buf = new_metal_buffer(
                    self.ctx.device,
                    per_glass_uniforms,
                    MTLResourceOptions::StorageModeShared,
                );
                encoder.setVertexBuffer_offset_atIndex(Some(&buf), 0, 1);
                Some(buf)
            };
            encoder.setVertexBytes_length_atIndex(uniforms_ptr, uniforms_len, 2);
            encoder.setFragmentTexture_atIndex(Some(&*bufs.backdrop_texture), 0);
            encoder.setFragmentTexture_atIndex(Some(&*bufs.blur_pong_texture), 1);

            encoder
                .drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount(
                    MTLPrimitiveType::Triangle,
                    6,
                    MTLIndexType::UInt16,
                    &self.resources.quad_indices,
                    0,
                    per_glass_uniforms.len(),
                );
        }
        per_glass_uniforms.clear();
    }

    fn draw_rects(&mut self, layer_idx: usize, layer: &Layer) {
        if layer.rects.is_empty() {
            // It's a mac assertion error to create an empty metal buffer, so exit early
            return;
        }

        let mut per_rect_uniforms = Vec::new();
        let mut per_rim_uniforms = Vec::new();
        let mut per_glass_uniforms = Vec::new();
        for (rect_idx, rect) in layer.rects.iter().enumerate() {
            let scale_factor = self.scene.scale_factor();
            let bounds = rect.bounds * scale_factor;

            let dash = rect
                .border
                .dash
                .map(|mut dash| {
                    dash.dash_length *= scale_factor;
                    dash.gap_length *= scale_factor;
                    dash
                })
                .unwrap_or_default();
            let horizontal_gap = get_best_dash_gap(bounds.width(), dash);
            let vertical_gap = get_best_dash_gap(bounds.height(), dash);
            let dash_length = dash.dash_length;
            let gap_lengths = Vector2F::new(horizontal_gap, vertical_gap);

            if let Some(drop_shadow) = rect.drop_shadow {
                self.flush_liquid_glass_batch(&mut per_glass_uniforms);
                self.flush_specular_rim_batch(&mut per_rim_uniforms);
                let sigma = drop_shadow.blur_radius;
                let padding = drop_shadow.spread_radius * self.scene.scale_factor();
                let shadow_origin =
                    bounds.origin() + drop_shadow.offset * self.scene.scale_factor() - padding;
                let shadow_size = bounds.size() + vec2f(2. * padding, 2. * padding);
                self.record_dirty_rect(RectF::new(shadow_origin, shadow_size));

                let min_dimension = f32::min(shadow_size.x(), shadow_size.y());

                let corner_radius = crate::rendering::CornerRadius::from_ui_corner_radius(
                    rect.corner_radius,
                    scale_factor,
                    min_dimension,
                );

                // For the drop shadow case, we pass in a rect with the bounds
                // of the shadow and render that before rendering the actual rect.
                per_rect_uniforms.push(shader::PerRectUniforms::new(
                    shadow_origin.into(),
                    shadow_size.into(),
                    corner_radius,
                    0_f32,
                    0_f32,
                    0_f32,
                    0_f32,
                    Vector2F::zero().into(),
                    Vector2F::zero().into(),
                    ColorU::transparent_black().to_f32().into(),
                    ColorU::transparent_black().to_f32().into(),
                    Vector2F::zero().into(),
                    Vector2F::zero().into(),
                    ColorU::transparent_black().to_f32().into(),
                    ColorU::transparent_black().to_f32().into(),
                    false,
                    ColorU::transparent_black().to_f32().into(),
                    (drop_shadow.offset * self.scene.scale_factor()).into(),
                    drop_shadow.color.to_f32().into(),
                    sigma * self.scene.scale_factor(),
                    padding,
                    dash_length,
                    gap_lengths.into(),
                ));
            }

            let min_dimension = f32::min(bounds.height(), bounds.width());
            let corner_radius = crate::rendering::CornerRadius::from_ui_corner_radius(
                rect.corner_radius,
                scale_factor,
                min_dimension,
            );

            if let Some(glass) = rect.backdrop_glass {
                // Flush preceding rects (including this rect's drop shadow) before snapshotting
                // the backdrop so the glass refracts everything behind it cleanly.
                self.flush_specular_rim_batch(&mut per_rim_uniforms);
                self.flush_rect_batch(&mut per_rect_uniforms);

                let can_reuse_snapshot = self.captured_backdrop.as_ref().is_some_and(|cap| {
                    let (_, pad_px) = self.glass_pad_px(glass);
                    let max_dims = self
                        .resources
                        .window_glass_targets
                        .get(&self.window_id)
                        .map(|t| (t.width, t.height));
                    let Some((max_w, max_h)) = max_dims else {
                        return false;
                    };
                    let Some(needed) = PixelRoi::from_bounds_padded(bounds, pad_px, max_w, max_h)
                    else {
                        return false;
                    };
                    (cap.blur_radius - glass.blur_radius).abs() <= 0.5
                        && cap.roi.contains(needed)
                        && !cap.dirty_rects.iter().any(|dirty| dirty.intersects(bounds))
                });
                if !can_reuse_snapshot {
                    self.flush_liquid_glass_batch(&mut per_glass_uniforms);
                }

                if let Some(mapping) =
                    self.ensure_backdrop_for_glass(layer_idx, rect_idx, glass, bounds)
                {
                    per_glass_uniforms.push(shader::PerGlassRectUniforms::new(
                        bounds.origin().into(),
                        bounds.size().into(),
                        corner_radius.clone(),
                        glass.tint.to_f32().into(),
                        glass.refraction_width * scale_factor,
                        glass.refraction_strength * scale_factor,
                        glass.specular_intensity,
                        if glass.is_dark { 1.0 } else { 0.0 },
                        mapping,
                    ));
                    self.record_dirty_rect(bounds);

                    let has_border = rect.border.top_width() > 0.0
                        || rect.border.right_width() > 0.0
                        || rect.border.bottom_width() > 0.0
                        || rect.border.left_width() > 0.0;
                    if has_border {
                        self.flush_liquid_glass_batch(&mut per_glass_uniforms);
                        per_rect_uniforms.push(shader::PerRectUniforms::new(
                            bounds.origin().into(),
                            bounds.size().into(),
                            corner_radius.clone(),
                            rect.border.top_width() * scale_factor,
                            rect.border.right_width() * scale_factor,
                            rect.border.bottom_width() * scale_factor,
                            rect.border.left_width() * scale_factor,
                            Vector2F::zero().into(),
                            Vector2F::zero().into(),
                            ColorU::transparent_black().to_f32().into(),
                            ColorU::transparent_black().to_f32().into(),
                            rect.border.color.start().into(),
                            rect.border.color.end().into(),
                            rect.border.color.start_color().to_f32().into(),
                            rect.border.color.end_color().to_f32().into(),
                            false,
                            ColorU::transparent_black().to_f32().into(),
                            Vector2F::zero().into(),
                            ColorU::transparent_black().to_f32().into(),
                            0_f32,
                            0_f32,
                            dash_length,
                            gap_lengths.into(),
                        ));
                    }
                    if let Some(rim) = rect.specular_rim {
                        self.flush_liquid_glass_batch(&mut per_glass_uniforms);
                        self.flush_rect_batch(&mut per_rect_uniforms);
                        Self::push_specular_rim_uniform(
                            &mut per_rim_uniforms,
                            bounds,
                            corner_radius,
                            rim,
                            scale_factor,
                        );
                    }
                } else {
                    // Direct-rendering fallback when offscreen glass allocation is unavailable
                    // (e.g., drawable exceeds texture limits): paint a translucent tinted card.
                    let tint = glass.tint.to_f32();
                    per_rect_uniforms.push(shader::PerRectUniforms::new(
                        bounds.origin().into(),
                        bounds.size().into(),
                        corner_radius.clone(),
                        rect.border.top_width() * scale_factor,
                        rect.border.right_width() * scale_factor,
                        rect.border.bottom_width() * scale_factor,
                        rect.border.left_width() * scale_factor,
                        Vector2F::zero().into(),
                        Vector2F::zero().into(),
                        tint.into(),
                        tint.into(),
                        rect.border.color.start().into(),
                        rect.border.color.end().into(),
                        rect.border.color.start_color().to_f32().into(),
                        rect.border.color.end_color().to_f32().into(),
                        false,
                        ColorU::transparent_black().to_f32().into(),
                        Vector2F::zero().into(),
                        ColorU::transparent_black().to_f32().into(),
                        0_f32,
                        0_f32,
                        dash_length,
                        gap_lengths.into(),
                    ));
                    if let Some(rim) = rect.specular_rim {
                        self.flush_rect_batch(&mut per_rect_uniforms);
                        Self::push_specular_rim_uniform(
                            &mut per_rim_uniforms,
                            bounds,
                            corner_radius,
                            rim,
                            scale_factor,
                        );
                    }
                }
                continue;
            }

            let has_border = rect.border.top_width() > 0.0
                || rect.border.right_width() > 0.0
                || rect.border.bottom_width() > 0.0
                || rect.border.left_width() > 0.0;
            let has_background = !matches!(rect.background, Fill::None);

            if let Some(rim) = rect.specular_rim {
                self.flush_liquid_glass_batch(&mut per_glass_uniforms);
                self.record_dirty_rect(bounds);
                if has_background || has_border {
                    self.flush_specular_rim_batch(&mut per_rim_uniforms);
                    per_rect_uniforms.push(shader::PerRectUniforms::new(
                        bounds.origin().into(),
                        bounds.size().into(),
                        corner_radius.clone(),
                        rect.border.top_width() * scale_factor,
                        rect.border.right_width() * scale_factor,
                        rect.border.bottom_width() * scale_factor,
                        rect.border.left_width() * scale_factor,
                        rect.background.start().into(),
                        rect.background.end().into(),
                        rect.background.start_color().to_f32().into(),
                        rect.background.end_color().to_f32().into(),
                        rect.border.color.start().into(),
                        rect.border.color.end().into(),
                        rect.border.color.start_color().to_f32().into(),
                        rect.border.color.end_color().to_f32().into(),
                        false,
                        ColorU::transparent_black().to_f32().into(),
                        Vector2F::zero().into(),
                        ColorU::transparent_black().to_f32().into(),
                        0_f32,
                        0_f32,
                        dash_length,
                        gap_lengths.into(),
                    ));
                }
                self.flush_rect_batch(&mut per_rect_uniforms);
                Self::push_specular_rim_uniform(
                    &mut per_rim_uniforms,
                    bounds,
                    corner_radius,
                    rim,
                    scale_factor,
                );
                continue;
            }

            self.flush_liquid_glass_batch(&mut per_glass_uniforms);
            self.flush_specular_rim_batch(&mut per_rim_uniforms);
            if has_background || has_border {
                self.record_dirty_rect(bounds);
            }
            per_rect_uniforms.push(shader::PerRectUniforms::new(
                bounds.origin().into(),
                bounds.size().into(),
                corner_radius,
                rect.border.top_width() * scale_factor,
                rect.border.right_width() * scale_factor,
                rect.border.bottom_width() * scale_factor,
                rect.border.left_width() * scale_factor,
                rect.background.start().into(),
                rect.background.end().into(),
                rect.background.start_color().to_f32().into(),
                rect.background.end_color().to_f32().into(),
                rect.border.color.start().into(),
                rect.border.color.end().into(),
                rect.border.color.start_color().to_f32().into(),
                rect.border.color.end_color().to_f32().into(),
                false,
                ColorU::transparent_black().to_f32().into(),
                Vector2F::zero().into(),
                ColorU::transparent_black().to_f32().into(),
                0_f32,
                0_f32,
                dash_length,
                gap_lengths.into(),
            ));
        }

        self.flush_liquid_glass_batch(&mut per_glass_uniforms);
        self.flush_rect_batch(&mut per_rect_uniforms);
        self.flush_specular_rim_batch(&mut per_rim_uniforms);
    }

    fn draw_glyphs(&mut self, layer: &Layer) {
        if layer.glyphs.is_empty() {
            // It's a mac assertion error to create an empty metal buffer, so exit early
            return;
        }

        let encoder = self.encoder();
        encoder.setRenderPipelineState(&self.resources.draw_glyphs_pipeline_state);
        // SAFETY: index 0 binds the shared quad vertex buffer, which outlives the draw calls.
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(&self.resources.quad_vertices), 0, 0);
        }

        let scale_factor = self.scene.scale_factor();

        let mut texture_to_glyph: HashMap<TextureId, Vec<shader::PerGlyphUniforms>> =
            HashMap::new();
        let mut glyph_dirty_bounds: Option<RectF> = None;
        for glyph in &layer.glyphs {
            let glyph_position = glyph.position * scale_factor;
            let subpixel_alignment = SubpixelAlignment::new(glyph_position);

            match self.resources.glyph_cache.get(
                glyph.glyph_key,
                self.scene.scale_factor(),
                subpixel_alignment,
                &|atlas_size| create_new_texture_atlas(atlas_size, self.ctx.device),
                &insert_glyph_into_texture,
                &|glyph_key, scale, alignment| {
                    self.ctx.glyph_raster_bounds(glyph_key, scale, alignment)
                },
                &|glyph_key, scale, subpixel_alignment, glyph_config, format| {
                    self.ctx.rasterize_glyph(
                        glyph_key,
                        scale,
                        subpixel_alignment,
                        glyph_config,
                        format,
                    )
                },
            ) {
                Ok(Some(gto)) => {
                    let (fade_start, fade_end) = match &glyph.fade {
                        None => (&0.0, &-1.0),
                        Some(GlyphFade::Horizontal { start, end }) => (start, end),
                    };

                    // Adjust the horizontal position by the subpixel alignment
                    // so that we only shift the glyph over by the amount that
                    // isn't accounted for in the subpixel-rasterized glyph.
                    let glyph_position = glyph_position - subpixel_alignment.to_offset();

                    // Make sure to pass the glyph size in the atlas
                    // Not the size of the render bounds (which may be smaller)
                    // If you pass the render bounds as the size, the shader
                    // will try to sample from a smaller area than the size
                    // in the atlas, leading to artifacts.
                    let uv_region = gto.allocated_region.uv_region;
                    let glyph_origin = glyph_position + gto.raster_bounds.origin();
                    let glyph_size = gto.allocated_region.pixel_region.size().to_f32();
                    if self.captured_backdrop.is_some() {
                        let glyph_rect = RectF::new(glyph_origin, glyph_size);
                        glyph_dirty_bounds = Some(match glyph_dirty_bounds {
                            Some(existing) => existing.union_rect(glyph_rect),
                            None => glyph_rect,
                        });
                    }
                    let uniform = shader::PerGlyphUniforms::new(
                        glyph_origin.into(),
                        glyph_size.into(),
                        uv_region.origin_x(),
                        uv_region.origin_y(),
                        uv_region.width(),
                        uv_region.height(),
                        fade_start * scale_factor,
                        fade_end * scale_factor,
                        glyph.color.to_f32().into(),
                        gto.is_emoji,
                    );

                    if let Some(per_glyph_uniforms) = texture_to_glyph.get_mut(&gto.texture_id) {
                        per_glyph_uniforms.push(uniform);
                    } else {
                        texture_to_glyph.insert(gto.texture_id, vec![uniform]);
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    report_error!(
                        "Unable to get glyph out of glyph cache",
                        extra: { "glyph" => ?glyph }
                    );
                    return;
                }
            }
        }

        if texture_to_glyph.is_empty() {
            // Early exit if there are no glyphs to render, as it causes a debug assert
            // failure in the metal code to create an empty metal buffer.
            return;
        }
        if let Some(dirty) = glyph_dirty_bounds {
            self.record_dirty_rect(dirty);
        }

        for (texture_id, per_glyph_uniforms) in texture_to_glyph {
            let per_glyph_uniforms_buffer = new_metal_buffer(
                self.ctx.device,
                &per_glyph_uniforms,
                MTLResourceOptions::StorageModeManaged,
            );

            let uniforms = shader::Uniforms::new(self.ctx.drawable_size.into());
            let uniforms_ptr = NonNull::from(&uniforms).cast::<c_void>();
            let uniforms_len = mem::size_of::<shader::Uniforms>();

            let texture = self
                .resources
                .glyph_cache
                .texture(&texture_id)
                .expect("texture ID should be in atlas");

            // SAFETY: the per-glyph uniform buffer, `uniforms` value, bound texture, and quad
            // index buffer outlive this encoded draw call, and the bound sizes/indices match the
            // shader bindings.
            unsafe {
                let encoder = self.encoder();
                encoder.setVertexBuffer_offset_atIndex(Some(&per_glyph_uniforms_buffer), 0, 1);
                encoder.setVertexBytes_length_atIndex(uniforms_ptr, uniforms_len, 2);
                encoder.setFragmentTexture_atIndex(Some(&**texture), 0);
                encoder
                    .drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount(
                        MTLPrimitiveType::Triangle,
                        6,
                        MTLIndexType::UInt16,
                        &self.resources.quad_indices,
                        0,
                        per_glyph_uniforms.len(),
                    );
            }
        }
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        if let EncoderTarget::Offscreen { encoder, .. } = &mut self.target
            && let Some(enc) = encoder.take()
        {
            enc.endEncoding();
        }
        self.resources.texture_cache.end_frame();
    }
}

fn new_metal_buffer<T>(
    device: &ProtocolObject<dyn MTLDevice>,
    data: &[T],
    options: MTLResourceOptions,
) -> Retained<ProtocolObject<dyn MTLBuffer>> {
    // SAFETY: `data` points to `size_of_val(data)` initialized bytes; Metal copies them into the
    // new buffer, so the pointer only needs to be valid for the duration of this call.
    unsafe {
        device.newBufferWithBytes_length_options(
            NonNull::new(data.as_ptr() as *mut c_void).expect("buffer data pointer is non-null"),
            std::mem::size_of_val(data),
            options,
        )
    }
    .expect("device should create a buffer")
}

mod shader {
    #![allow(non_upper_case_globals)]
    #![allow(non_camel_case_types)]
    #![allow(non_snake_case)]
    // Temporarily silence the warning coming from https://github.com/rust-lang/rust-bindgen/issues/1651
    #![allow(unknown_lints)]

    use pathfinder_color::ColorF;
    use pathfinder_geometry::vector::{
        Vector2F as PathfinderVector2F, Vector4F as PathfinderVector4F,
    };
    pub use shader_types::*;

    mod shader_types {
        // Bindgen deferences null pointers in generated test code, see:
        // https://github.com/rust-lang/rust-bindgen/issues/1651
        #![allow(deref_nullptr)]
        include!(concat!(env!("OUT_DIR"), "/shader_types.rs"));
    }

    pub struct Vector2F(vector_float2);
    pub struct Vector4F(vector_float4);

    impl Vector2F {
        pub fn new(x: f32, y: f32) -> Self {
            let y = y.to_bits();
            let mut vec = (y as vector_float2) << 32;
            let x = x.to_bits();
            vec |= x as vector_float2;
            Self(vec)
        }
    }

    impl From<PathfinderVector2F> for Vector2F {
        fn from(vec: PathfinderVector2F) -> Self {
            Self::new(vec.x(), vec.y())
        }
    }

    impl Vector4F {
        pub fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
            let w = w.to_bits();
            let mut vec = w as vector_float4;
            vec <<= 32;
            let z = z.to_bits();
            vec |= z as vector_float4;
            vec <<= 32;
            let y = y.to_bits();
            vec |= y as vector_float4;
            vec <<= 32;
            let x = x.to_bits();
            vec |= x as vector_float4;
            Self(vec)
        }
    }

    impl From<PathfinderVector4F> for Vector4F {
        fn from(vec: PathfinderVector4F) -> Self {
            Self::new(vec.x(), vec.y(), vec.z(), vec.w())
        }
    }

    impl From<ColorF> for Vector4F {
        fn from(color: ColorF) -> Self {
            Self::new(color.r(), color.g(), color.b(), color.a())
        }
    }

    impl PerRectUniforms {
        #[allow(clippy::too_many_arguments)]
        pub fn new(
            origin: Vector2F,
            size: Vector2F,
            corner_radius: crate::rendering::CornerRadius,
            border_top: f32,
            border_right: f32,
            border_bottom: f32,
            border_left: f32,
            background_start: Vector2F,
            background_end: Vector2F,
            background_start_color: Vector4F,
            background_end_color: Vector4F,
            border_start: Vector2F,
            border_end: Vector2F,
            border_start_color: Vector4F,
            border_end_color: Vector4F,
            is_icon: bool,
            icon_color: Vector4F,
            drop_shadow_offsets: Vector2F,
            drop_shadow_color: Vector4F,
            drop_shadow_sigma: f32,
            drop_shadow_padding_factor: f32,
            dash_length: f32,
            gap_lengths: Vector2F,
        ) -> Self {
            Self {
                origin: origin.0,
                size: size.0,
                corner_radius_top_left: corner_radius.top_left,
                corner_radius_top_right: corner_radius.top_right,
                corner_radius_bottom_left: corner_radius.bottom_left,
                corner_radius_bottom_right: corner_radius.bottom_right,
                border_top,
                border_right,
                border_bottom,
                border_left,
                background_start: background_start.0,
                background_end: background_end.0,
                background_start_color: background_start_color.0,
                background_end_color: background_end_color.0,
                border_start: border_start.0,
                border_end: border_end.0,
                border_start_color: border_start_color.0,
                border_end_color: border_end_color.0,
                is_icon: is_icon as i32,
                icon_color: icon_color.0,
                drop_shadow_offsets: drop_shadow_offsets.0,
                drop_shadow_color: drop_shadow_color.0,
                drop_shadow_sigma,
                drop_shadow_padding_factor,
                dash_length,
                gap_lengths: gap_lengths.0,
            }
        }
    }

    impl PerGlyphUniforms {
        #[allow(clippy::too_many_arguments)]
        pub fn new(
            origin: Vector2F,
            size: Vector2F,
            uv_left: f32,
            uv_top: f32,
            uv_width: f32,
            uv_height: f32,
            fade_start: f32,
            fade_end: f32,
            color: Vector4F,
            is_emoji: bool,
        ) -> Self {
            Self {
                origin: origin.0,
                size: size.0,
                color: color.0,
                uv_left,
                uv_top,
                uv_width,
                uv_height,
                fade_start,
                fade_end,
                is_emoji: is_emoji as i32,
                __bindgen_padding_0: Default::default(),
            }
        }
    }

    impl Uniforms {
        pub fn new(viewport_size: Vector2F) -> Self {
            Self {
                viewport_size: viewport_size.0,
            }
        }
    }

    impl PerGlassRectUniforms {
        #[allow(clippy::too_many_arguments)]
        pub fn new(
            origin: Vector2F,
            size: Vector2F,
            corner_radius: crate::rendering::CornerRadius,
            tint_color: Vector4F,
            refraction_width: f32,
            refraction_strength: f32,
            specular_intensity: f32,
            is_dark: f32,
            mapping: super::RoiUvMapping,
        ) -> Self {
            Self {
                origin: origin.0,
                size: size.0,
                corner_radius_top_left: corner_radius.top_left,
                corner_radius_top_right: corner_radius.top_right,
                corner_radius_bottom_left: corner_radius.bottom_left,
                corner_radius_bottom_right: corner_radius.bottom_right,
                tint_color: tint_color.0,
                refraction_width,
                refraction_strength,
                specular_intensity,
                is_dark,
                roi_origin: Vector2F::from(mapping.roi_origin).0,
                backdrop_inv_size: Vector2F::from(mapping.backdrop_inv_size).0,
                backdrop_uv_min: Vector2F::from(mapping.backdrop_uv_min).0,
                backdrop_uv_max: Vector2F::from(mapping.backdrop_uv_max).0,
                blur_uv_scale: Vector2F::from(mapping.blur_uv_scale).0,
                blur_uv_min: Vector2F::from(mapping.blur_uv_min).0,
                blur_uv_max: Vector2F::from(mapping.blur_uv_max).0,
                _padding: Vector2F::new(0.0, 0.0).0,
            }
        }
    }

    impl PerSpecularRimUniforms {
        #[allow(clippy::too_many_arguments)]
        pub fn new(
            origin: Vector2F,
            size: Vector2F,
            corner_radius: crate::rendering::CornerRadius,
            highlight_color: Vector4F,
            outer_hairline_color: Vector4F,
            rim_width: f32,
            intensity: f32,
            corner_boost: f32,
            hairline_width: f32,
        ) -> Self {
            Self {
                origin: origin.0,
                size: size.0,
                corner_radius_top_left: corner_radius.top_left,
                corner_radius_top_right: corner_radius.top_right,
                corner_radius_bottom_left: corner_radius.bottom_left,
                corner_radius_bottom_right: corner_radius.bottom_right,
                highlight_color: highlight_color.0,
                outer_hairline_color: outer_hairline_color.0,
                rim_width,
                intensity,
                corner_boost,
                hairline_width,
            }
        }
    }

    impl BlurUniforms {
        pub fn new(
            texel_size: Vector2F,
            uv_scale: Vector2F,
            uv_min: Vector2F,
            uv_max: Vector2F,
            offset: f32,
        ) -> Self {
            Self {
                texel_size: texel_size.0,
                uv_scale: uv_scale.0,
                uv_min: uv_min.0,
                uv_max: uv_max.0,
                offset,
                _padding: 0.0,
            }
        }
    }
}

pub(super) struct MetalDrawContext<'a> {
    pub(super) device: &'a ProtocolObject<dyn MTLDevice>,
    pub(super) drawable: &'a ProtocolObject<dyn CAMetalDrawable>,
    pub(super) drawable_size: Vector2F,
    rasterize_glyph_fn: &'a RasterizeGlyphFn<'a>,
    glyph_raster_bounds_fn: &'a GlyphRasterBoundsFn<'a>,
}

impl MetalDrawContext<'_> {
    pub(super) fn rasterize_glyph(
        &self,
        glyph_key: GlyphKey,
        scale: Vector2F,
        subpixel_alignment: SubpixelAlignment,
        glyph_config: &rendering::GlyphConfig,
        format: canvas::RasterFormat,
    ) -> anyhow::Result<RasterizedGlyph> {
        (self.rasterize_glyph_fn)(glyph_key, scale, subpixel_alignment, glyph_config, format)
    }

    pub(super) fn glyph_raster_bounds(
        &self,
        glyph_key: GlyphKey,
        scale: Vector2F,
        glyph_config: &rendering::GlyphConfig,
    ) -> anyhow::Result<RectI> {
        (self.glyph_raster_bounds_fn)(glyph_key, scale, glyph_config)
    }
}

impl super::super::Renderer for Renderer {
    fn render(&mut self, scene: &Scene, window: &WindowState, font_cache: &fonts::Cache) {
        // SAFETY: `render` is called via `warp_update_layer`, which is only be invoked for
        // windows created via Window::open() and always sets a non-`None` device.
        #[allow(irrefutable_let_patterns)]
        let Device::Metal(metal_device) = window
            .device()
            .expect("render is only called for a window that has a real display")
        else {
            report_error!("Metal renderer called with non-metal device");
            return;
        };
        let metal_device: &ProtocolObject<dyn MTLDevice> = metal_device;

        let metal_layer = window.metal_layer();
        let presents_with_transaction = metal_layer.presentsWithTransaction();
        let drawable = metal_layer
            .nextDrawable()
            .expect("CAMetalLayer with allowsNextDrawableTimeout disabled always vends a drawable");

        let ctx = &MetalDrawContext {
            device: metal_device,
            drawable: &drawable,
            drawable_size: window.physical_size(),
            rasterize_glyph_fn: &|glyph_key, scale, subpixel_alignment, glyph_config, format| {
                font_cache.rasterized_glyph(
                    glyph_key,
                    scale,
                    subpixel_alignment,
                    glyph_config,
                    format,
                )
            },
            glyph_raster_bounds_fn: &|glyph_key, scale, alignment| {
                font_cache.glyph_raster_bounds(glyph_key, scale, alignment)
            },
        };

        let capture_callback = window.capture_callback.borrow_mut().take();
        let should_capture = capture_callback.is_some();
        let captured = Self::render(
            self,
            window.id(),
            scene,
            ctx,
            should_capture,
            presents_with_transaction,
        );
        if let (Some(frame), Some(callback)) = (captured, capture_callback) {
            callback(frame);
        }
    }

    fn resize(&mut self, _window: &WindowState) {
        // TODO(alokedesai): Backport the optimization to only set the size of surface when a
        // window is resized to the Metal renderer.
    }
}

/// Writes the bytes of the `glyph` into a region of the current texture identified by `region`.
fn insert_glyph_into_texture(
    region: AllocatedRegion,
    glyph: &RasterizedGlyph,
    texture: &mut Retained<ProtocolObject<dyn MTLTexture>>,
) {
    let region = MTLRegion {
        origin: MTLOrigin {
            x: region.pixel_region.origin_x() as usize,
            y: region.pixel_region.origin_y() as usize,
            z: 0,
        },
        size: MTLSize {
            width: region.pixel_region.width() as usize,
            height: region.pixel_region.height() as usize,
            depth: 1,
        },
    };

    let bytes_per_row: usize = 4 * (glyph.canvas.size.x() as usize);
    // SAFETY: the glyph canvas holds at least `bytes_per_row * region.height` bytes laid out to
    // match the destination region.
    unsafe {
        texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
            region,
            0,
            NonNull::new(glyph.canvas.pixels.as_slice().as_ptr() as *mut c_void)
                .expect("glyph canvas pixel pointer is non-null"),
            bytes_per_row,
        );
    }
}

fn try_create_private_texture(
    device: &ProtocolObject<dyn MTLDevice>,
    pixel_format: MTLPixelFormat,
    width: usize,
    height: usize,
    usage: MTLTextureUsage,
) -> Option<Retained<ProtocolObject<dyn MTLTexture>>> {
    if width == 0
        || height == 0
        || width > MAX_OFFSCREEN_TEXTURE_DIM
        || height > MAX_OFFSCREEN_TEXTURE_DIM
    {
        return None;
    }
    let descriptor = MTLTextureDescriptor::new();
    descriptor.setPixelFormat(pixel_format);
    descriptor.setStorageMode(MTLStorageMode::Private);
    descriptor.setUsage(usage);
    // SAFETY: width and height are non-zero and validated against `MAX_OFFSCREEN_TEXTURE_DIM`.
    unsafe {
        descriptor.setWidth(width);
        descriptor.setHeight(height);
    }
    device.newTextureWithDescriptor(&descriptor)
}

/// Creates a new texture atlas for use in the cache.
fn create_new_texture_atlas(
    atlas_size: usize,
    device: &ProtocolObject<dyn MTLDevice>,
) -> Retained<ProtocolObject<dyn MTLTexture>> {
    let texture_descriptor = MTLTextureDescriptor::new();
    texture_descriptor.setPixelFormat(MTLPixelFormat::RGBA8Unorm);
    // SAFETY: `atlas_size` is a fixed, valid texture dimension within Metal limits.
    unsafe {
        texture_descriptor.setWidth(atlas_size);
        texture_descriptor.setHeight(atlas_size);
    }
    device
        .newTextureWithDescriptor(&texture_descriptor)
        .expect("device should create an atlas texture")
}

#[cfg(test)]
#[path = "renderer_tests.rs"]
mod tests;
