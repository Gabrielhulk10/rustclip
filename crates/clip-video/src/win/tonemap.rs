//! HDR to SDR, on the GPU.
//!
//! Adapted from Rewind, `src/enhance.rs`. The curve is different: SDR parts of the picture stay as they are and only
//! what is brighter than SDR white is compressed.

use std::ffi::c_void;

use windows::core::{s, w, Interface, HRESULT, PCSTR};
use windows::Win32::Foundation::{FreeLibrary, E_FAIL};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11UnorderedAccessView,
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_UNORDERED_ACCESS, D3D11_BUFFER_DESC,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_IMMUTABLE,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

use super::{filled, WinResult};

const SHADER: &str = r"
cbuffer Params : register(b0) { uint2 size; float scale; float unused; };
Texture2D<float4> source : register(t0);
RWTexture2D<unorm float4> target : register(u0);

static const float KNEE = 0.85;

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    float3 c = max(source.Load(int3(id.xy, 0)).rgb, 0.0) * scale;
    float peak = max(c.r, max(c.g, c.b));
    if (peak > KNEE) {
        float over = (peak - KNEE) / (1.0 - KNEE);
        c *= (KNEE + (1.0 - KNEE) * over / (1.0 + over)) / peak;
    }
    c = c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
    target[id.xy] = float4(saturate(c), 1.0);
}
";

#[repr(C)]
struct Params {
    width: u32,
    height: u32,
    scale: f32,
    unused: f32,
}

type Compile = unsafe extern "system" fn(
    *const c_void,
    usize,
    PCSTR,
    *const c_void,
    *mut c_void,
    PCSTR,
    PCSTR,
    u32,
    u32,
    *mut *mut c_void,
    *mut *mut c_void,
) -> HRESULT;

/// Loads the compiler only on HDR monitors and only for the time it takes, so it never stays in memory.
fn compile() -> WinResult<Vec<u8>> {
    // SAFETY: the signature is the documented one of D3DCompile. The blob's own code is in the library, so its bytes
    // are copied and the blob is released before the library goes.
    unsafe {
        let library = LoadLibraryExW(w!("d3dcompiler_47.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        let result = (|| {
            let address = GetProcAddress(library, s!("D3DCompile")).ok_or_else(windows::core::Error::from_win32)?;
            let d3d_compile: Compile = std::mem::transmute(address);
            let mut blob = std::ptr::null_mut();
            d3d_compile(
                SHADER.as_ptr().cast(),
                SHADER.len(),
                PCSTR::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                s!("main"),
                s!("cs_5_0"),
                1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
                0,
                &mut blob,
                std::ptr::null_mut(),
            )
            .ok()?;
            let blob = filled((!blob.is_null()).then(|| ID3DBlob::from_raw(blob)))?;
            let bytes: *const u8 = blob.GetBufferPointer().cast();
            Ok(std::slice::from_raw_parts(bytes, blob.GetBufferSize()).to_vec())
        })();
        let _ = FreeLibrary(library);
        result
    }
}

pub struct ToneMapper {
    pub size: (u32, u32),
    shader: ID3D11ComputeShader,
    params: ID3D11Buffer,
    pub output: ID3D11Texture2D,
    output_view: ID3D11UnorderedAccessView,
}

impl ToneMapper {
    /// `sdr_white` is the brightness of SDR white in the source, where 1.0 is 80 nits.
    pub fn new(device: &ID3D11Device, size: (u32, u32), sdr_white: f32) -> WinResult<Self> {
        let code = compile()?;
        // SAFETY: every description is complete, and `params` outlives the call that reads it.
        unsafe {
            let mut shader = None;
            device.CreateComputeShader(&code, None, Some(&mut shader))?;

            let values = Params { width: size.0, height: size.1, scale: 1.0 / sdr_white.max(1.0), unused: 0.0 };
            let mut params = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: size_of::<Params>() as u32,
                    Usage: D3D11_USAGE_IMMUTABLE,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                Some(&D3D11_SUBRESOURCE_DATA { pSysMem: (&raw const values).cast(), ..Default::default() }),
                Some(&mut params),
            )?;

            // Not every GPU lets a shader write to BGRA; all of them accept RGBA.
            let mut failure = E_FAIL.into();
            for format in [DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM] {
                let (mut texture, mut view) = (None, None);
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: size.0,
                    Height: size.1,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_UNORDERED_ACCESS.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                    ..Default::default()
                };
                let made = device
                    .CreateTexture2D(&desc, None, Some(&mut texture))
                    .and_then(|()| filled(texture))
                    .and_then(|t| {
                        device.CreateUnorderedAccessView(&t, None, Some(&mut view))?;
                        Ok((t, filled(view)?))
                    });
                match made {
                    Ok((output, output_view)) => {
                        return Ok(Self { size, shader: filled(shader)?, params: filled(params)?, output, output_view })
                    }
                    Err(e) => failure = e,
                }
            }
            Err(failure)
        }
    }

    /// Leaves the result in `output`.
    pub fn apply(
        &self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
    ) -> WinResult<()> {
        // SAFETY: all objects belong to `device`, and the arrays live through the calls that read them.
        unsafe {
            let mut view = None;
            device.CreateShaderResourceView(source, None, Some(&mut view))?;
            context.CSSetShader(&self.shader, None);
            context.CSSetShaderResources(0, Some(&[view]));
            context.CSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            let target = [Some(self.output_view.clone())];
            context.CSSetUnorderedAccessViews(0, 1, Some(target.as_ptr()), None);
            context.Dispatch(self.size.0.div_ceil(8), self.size.1.div_ceil(8), 1);
            // The next step reads what this one wrote, so nothing may stay bound.
            let nothing: [Option<ID3D11UnorderedAccessView>; 1] = [None];
            context.CSSetUnorderedAccessViews(0, 1, Some(nothing.as_ptr()), None);
            context.CSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}
