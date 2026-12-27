//! Scales a picture and turns it into the NV12 the encoder wants, with the GPU's video processor.
//!
//! Adapted from Rewind, `src/capture.rs`. A surface is free when nobody else holds it, so there is no list of free
//! slots to keep in step, and surfaces are created only when they are needed.

use std::mem::ManuallyDrop;
use std::rc::Rc;

use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_RATIONAL,
    DXGI_SAMPLE_DESC,
};

use super::encoder::MAX_INSIDE;
use super::signal::{now, Done};
use super::tonemap::ToneMapper;
use super::{filled, WinResult};
use crate::geometry::{fit, Rect};
use crate::need::Need;
use crate::queue::MAX_WAITING;

/// One being filled, one to repeat while nothing moves, and the rest waiting for the encoder or inside it. They are
/// only created when a slow moment needs them, and freed a while after it: each takes 4 MB at 2580x1080.
const MAX_SURFACES: usize = 2 + MAX_WAITING + MAX_INSIDE;

/// An NV12 picture on the GPU.
pub struct Surface {
    pub texture: ID3D11Texture2D,
    /// The graphics card has finished writing it.
    pub done: Done,
}

/// Nobody holds it and the graphics card is not writing it: a repeat can leave the queue before it is made.
fn is_free(surface: &Rc<Surface>) -> bool {
    Rc::strong_count(surface) == 1 && surface.done.is_set()
}

pub struct Converter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    out: (u32, u32),
    fps: u32,
    sdr_white: f32,
    tone_mapper: Option<ToneMapper>,
    /// All of the size of the video, so they outlive a change of the source.
    surfaces: Vec<Rc<Surface>>,
    pub need: Need,
    setup: Option<Setup>,
}

/// Everything that depends on the size of the incoming texture.
struct Setup {
    size: (u32, u32),
    crop: Rect,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    /// The capture reuses few textures. Holding each one keeps its address from being given to another.
    inputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
}

impl Converter {
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        out: (u32, u32),
        fps: u32,
        sdr_white: f32,
    ) -> WinResult<Self> {
        Ok(Self {
            device: device.clone(),
            context: context.clone(),
            video_device: device.cast()?,
            video_context: context.cast()?,
            out,
            fps,
            sdr_white,
            tone_mapper: None,
            surfaces: Vec::new(),
            need: Need::default(),
            setup: None,
        })
    }

    /// Converts the `crop` part of `source`. `None` if every surface is still in use.
    pub fn convert(&mut self, source: &ID3D11Texture2D, crop: Rect) -> WinResult<Option<Rc<Surface>>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: writes to a local variable.
        unsafe { source.GetDesc(&mut desc) };
        let size = (desc.Width, desc.Height);
        self.prepare(size, crop)?;
        let Some(surface) = self.free_surface()? else {
            return Ok(None);
        };

        if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            if self.tone_mapper.as_ref().is_none_or(|t| t.size != size) {
                self.tone_mapper = Some(ToneMapper::new(&self.device, size, self.sdr_white)?);
            }
            let mapper = filled(self.tone_mapper.as_ref())?;
            mapper.apply(&self.device, &self.context, source)?;
            let mapped = mapper.output.clone();
            self.blt(&mapped, &surface)?;
        } else {
            self.blt(source, &surface)?;
        }
        // The capture takes its texture back as soon as we return, so the work must already be on its way.
        self.send(&surface);
        Ok(Some(surface))
    }

    /// Another surface with the same picture. Encoders do not all accept the same surface twice.
    pub fn duplicate(&mut self, from: &Surface) -> WinResult<Option<Rc<Surface>>> {
        let copy = self.free_surface()?;
        if let Some(copy) = &copy {
            // SAFETY: both textures have the same size and format, fixed for the life of the converter.
            unsafe { self.context.CopyResource(&copy.texture, &from.texture) };
            // Otherwise the copy could sit in a queue until the next new picture, with the encoder waiting for it.
            self.send(copy);
        }
        Ok(copy)
    }

    /// Sends the work to the graphics card, which says when `surface` is ready.
    fn send(&self, surface: &Surface) {
        // SAFETY: plain calls on live objects. The event stays open until its work is over: `keep_surfaces` checks, and at the
        // end of the session Windows holds the event by itself.
        unsafe {
            match self.context.cast::<ID3D11DeviceContext3>() {
                Ok(context) => context.Flush1(D3D11_CONTEXT_TYPE_ALL, surface.done.restart()),
                // Without it the surface counts as ready at once, and the encoder waits instead.
                Err(_) => self.context.Flush(),
            }
        }
    }

    /// A black picture, for when there is nothing to show yet.
    pub fn black(&mut self) -> WinResult<Option<Rc<Surface>>> {
        let texture = self.texture(self.out, DXGI_FORMAT_B8G8R8A8_UNORM)?;
        let mut view = None;
        // SAFETY: the texture was created as a render target.
        unsafe {
            self.device.CreateRenderTargetView(&texture, None, Some(&mut view))?;
            self.context.ClearRenderTargetView(&filled(view)?, &[0.0, 0.0, 0.0, 1.0]);
        }
        let (w, h) = self.out;
        self.convert(&texture, Rect { x: 0, y: 0, w, h })
    }

    /// Forgets everything that depends on the source, after an error.
    pub fn reset(&mut self) {
        self.setup = None;
        self.tone_mapper = None;
    }

    /// Forgets the textures of a capture that has been closed.
    pub fn forget_inputs(&mut self) {
        if let Some(s) = &mut self.setup {
            s.inputs.clear();
        }
    }

    fn texture(&self, size: (u32, u32), format: DXGI_FORMAT) -> WinResult<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: the description is complete and the out pointer is a local variable.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        filled(texture)
    }

    fn free_surface(&mut self) -> WinResult<Option<Rc<Surface>>> {
        let taken = self.surfaces.iter().filter(|s| !is_free(s)).count();
        if let Some(enough) = self.need.see(taken + 1, self.surfaces.len(), now()) {
            self.keep_surfaces(enough);
        }
        if let Some(free) = self.surfaces.iter().find(|s| is_free(s)) {
            return Ok(Some(free.clone()));
        }
        if self.surfaces.len() >= MAX_SURFACES {
            // Better one that the card is still writing than a lost picture: the card does its work in order.
            return Ok(self.surfaces.iter().find(|s| Rc::strong_count(s) == 1).cloned());
        }
        let begin = now();
        let surface = Rc::new(Surface { texture: self.texture(self.out, DXGI_FORMAT_NV12)?, done: Done::new()? });
        self.surfaces.push(surface.clone());
        let end = now();
        self.need.made(self.surfaces.len(), end - begin, end);
        Ok(Some(surface))
    }

    /// Frees the surfaces beyond `enough`, except those in use.
    fn keep_surfaces(&mut self, enough: usize) {
        let mut extra = self.surfaces.len().saturating_sub(enough);
        let outputs = self.setup.as_mut().map(|s| &mut s.outputs);
        let mut freed = Vec::new();
        self.surfaces.retain(|s| {
            let free = extra > 0 && is_free(s);
            if free {
                extra -= 1;
                freed.push(s.texture.clone());
            }
            !free
        });
        if let Some(outputs) = outputs {
            outputs.retain(|(t, _)| !freed.contains(t));
        }
        if !freed.is_empty() {
            self.need.freed(self.surfaces.len(), now());
        }
    }

    /// How the current setup writes to a surface. Made once for each.
    fn output(&mut self, target: &Surface) -> WinResult<ID3D11VideoProcessorOutputView> {
        let setup = filled(self.setup.as_mut())?;
        if let Some((_, view)) = setup.outputs.iter().find(|(t, _)| *t == target.texture) {
            return Ok(view.clone());
        }
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut view = None;
        // SAFETY: the description is complete and the out pointer is a local variable.
        unsafe {
            self.video_device.CreateVideoProcessorOutputView(
                &target.texture,
                &setup.enumerator,
                &desc,
                Some(&mut view),
            )?;
        }
        let view = filled(view)?;
        setup.outputs.push((target.texture.clone(), view.clone()));
        Ok(view)
    }

    fn prepare(&mut self, size: (u32, u32), crop: Rect) -> WinResult<()> {
        if self.setup.as_ref().is_none_or(|s| s.size != size) {
            self.setup = Some(self.create_setup(size)?);
        }
        let Some(setup) = self.setup.as_mut().filter(|s| s.crop != crop) else {
            return Ok(());
        };
        setup.crop = crop;
        // SAFETY: the rectangles are read before each call returns.
        unsafe {
            let (vc, vp) = (&self.video_context, &setup.processor);
            vc.VideoProcessorSetStreamSourceRect(vp, 0, true, Some(&rect(crop)));
            let target = rect(fit((crop.w, crop.h), self.out));
            vc.VideoProcessorSetStreamDestRect(vp, 0, true, Some(&target));
        }
        Ok(())
    }

    fn create_setup(&self, size: (u32, u32)) -> WinResult<Setup> {
        let rate = DXGI_RATIONAL { Numerator: self.fps, Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: size.0,
            InputHeight: size.1,
            OutputFrameRate: rate,
            OutputWidth: self.out.0,
            OutputHeight: self.out.1,
            Usage: if size == self.out { D3D11_VIDEO_USAGE_OPTIMAL_SPEED } else { D3D11_VIDEO_USAGE_OPTIMAL_QUALITY },
        };
        // The fields of the C structure, from the lowest bit: usage 1 (video processing), RGB range 1 bit (0 is
        // full), matrix 1 bit (1 is BT.709), xvYCC 1 bit, nominal range 2 bits (1 is 16-235, 2 is 0-255).
        let input = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 | 1 << 2 | 2 << 4 };
        let output = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 | 1 << 2 | 1 << 4 };
        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 {
                YCbCr: D3D11_VIDEO_COLOR_YCbCrA { Y: 16.0 / 255.0, Cb: 0.5, Cr: 0.5, A: 1.0 },
            },
        };
        // SAFETY: all objects belong to the same device, and the structures live through the calls.
        unsafe {
            let enumerator = self.video_device.CreateVideoProcessorEnumerator(&content)?;
            let processor = self.video_device.CreateVideoProcessor(&enumerator, 0)?;
            let vc = &self.video_context;
            let whole = Rect { x: 0, y: 0, w: self.out.0, h: self.out.1 };
            vc.VideoProcessorSetOutputTargetRect(&processor, true, Some(&rect(whole)));
            vc.VideoProcessorSetOutputBackgroundColor(&processor, true, &black);
            vc.VideoProcessorSetStreamColorSpace(&processor, 0, &input);
            vc.VideoProcessorSetOutputColorSpace(&processor, &output);
            // Keeps the driver from "improving" the picture.
            vc.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            Ok(Setup { size, crop: Rect::default(), enumerator, processor, outputs: Vec::new(), inputs: Vec::new() })
        }
    }

    fn blt(&mut self, source: &ID3D11Texture2D, target: &Surface) -> WinResult<()> {
        let output = self.output(target)?;
        let setup = filled(self.setup.as_mut())?;
        let known = setup.inputs.iter().find(|(t, _)| t == source);
        let view = if let Some((_, view)) = known {
            view.clone()
        } else {
            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV::default() },
            };
            let mut view = None;
            // SAFETY: the description is complete and the out pointer is a local variable.
            unsafe {
                self.video_device.CreateVideoProcessorInputView(source, &setup.enumerator, &desc, Some(&mut view))?;
            }
            let view = filled(view)?;
            if setup.inputs.len() >= 4 {
                setup.inputs.remove(0);
            }
            setup.inputs.push((source.clone(), view.clone()));
            view
        };
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(view)),
            ..Default::default()
        };
        // SAFETY: `stream` holds its own reference to the view, released right after the call.
        unsafe {
            let result =
                self.video_context.VideoProcessorBlt(&setup.processor, &output, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result
        }
    }
}

fn rect(r: Rect) -> RECT {
    RECT { left: r.x as i32, top: r.y as i32, right: (r.x + r.w) as i32, bottom: (r.y + r.h) as i32 }
}
