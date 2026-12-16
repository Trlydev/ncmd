//! `ncmd image convert` (replaces convertimage / convertimages) via Windows Imaging Component:
//! png, jpg, bmp, tif, gif, plus anything Windows can decode (webp, heic … with codecs installed).

use std::path::Path;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::{VARIANT, VT_R4};
use windows::core::{GUID, PWSTR};

use crate::util::h;

fn container_for(path: &Path) -> Result<(GUID, GUID)> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    // (container, pixel format to write)
    Ok(match ext.as_str() {
        "png" => (GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA),
        "jpg" | "jpeg" | "jfif" => (GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR),
        "bmp" => (GUID_ContainerFormatBmp, GUID_WICPixelFormat24bppBGR),
        "tif" | "tiff" => (GUID_ContainerFormatTiff, GUID_WICPixelFormat32bppBGRA),
        "gif" => (GUID_ContainerFormatGif, GUID_WICPixelFormat8bppIndexed),
        "" => bail!("{}: give the output file an extension (.png .jpg .bmp .tif .gif)", path.display()),
        e => bail!("can't write .{e} files (use .png .jpg .bmp .tif .gif)"),
    })
}

pub struct Convert {
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// JPEG quality 1-100
    pub quality: Option<u32>,
}

/// Convert / resize `src` into `dst` (format from the extension). Returns the output size.
pub fn convert(src: &Path, dst: &Path, o: &Convert) -> Result<(u32, u32)> {
    if !src.is_file() {
        bail!("{}: no such file", src.display());
    }
    let (container, pixfmt) = container_for(dst)?;
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let dec = f
            .CreateDecoderFromFilename(&h(&src.display().to_string()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .with_context(|| format!("{}: not an image Windows can read", src.display()))?;
        let frame = dec.GetFrame(0)?;
        let (mut w0, mut h0) = (0u32, 0u32);
        frame.GetSize(&mut w0, &mut h0)?;
        // size: both given = exact; one given = keep aspect ratio
        let (tw, th) = match (o.width, o.height) {
            (Some(w), Some(hh)) => (w, hh),
            (Some(w), None) => (w, ((h0 as u64 * w as u64) / w0.max(1) as u64).max(1) as u32),
            (None, Some(hh)) => (((w0 as u64 * hh as u64) / h0.max(1) as u64).max(1) as u32, hh),
            (None, None) => (w0, h0),
        };
        let mut source: IWICBitmapSource = windows_core::Interface::cast(&frame)?;
        if (tw, th) != (w0, h0) {
            let sc = f.CreateBitmapScaler()?;
            sc.Initialize(&source, tw, th, WICBitmapInterpolationModeHighQualityCubic)?;
            source = windows_core::Interface::cast(&sc)?;
        }
        let conv = f.CreateFormatConverter()?;
        conv.Initialize(&source, &pixfmt, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
        let source: IWICBitmapSource = windows_core::Interface::cast(&conv)?;

        let tmp = dst.with_extension(format!("{}.ncmd-tmp", dst.extension().unwrap_or_default().to_string_lossy()));
        let stream = f.CreateStream()?;
        stream.InitializeFromFilename(&h(&tmp.display().to_string()), 0x4000_0000 /* GENERIC_WRITE */)?;
        let enc = f.CreateEncoder(&container, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut fe: Option<IWICBitmapFrameEncode> = None;
        let mut props: Option<IPropertyBag2> = None;
        enc.CreateNewFrame(&mut fe, &mut props)?;
        let fe = fe.context("encoder gave no frame")?;
        if let (Some(q), Some(p)) = (o.quality, props.as_ref())
            && container == GUID_ContainerFormatJpeg
        {
            let mut name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
            let bag = PROPBAG2 { pstrName: PWSTR(name.as_mut_ptr()), ..Default::default() };
            let mut v = VARIANT::default();
            (*v.Anonymous.Anonymous).vt = VT_R4;
            (*v.Anonymous.Anonymous).Anonymous.fltVal = q.clamp(1, 100) as f32 / 100.0;
            p.Write(1, &bag, &v)?;
        }
        fe.Initialize(props.as_ref())?;
        fe.SetSize(tw, th)?;
        let mut pf = pixfmt;
        fe.SetPixelFormat(&mut pf)?;
        fe.WriteSource(&source, std::ptr::null())?;
        fe.Commit()?;
        enc.Commit()?;
        // the encoder objects keep the output stream (and file) open until released
        drop(fe);
        drop(props);
        drop(enc);
        drop(stream);
        std::fs::rename(&tmp, dst).with_context(|| format!("write {}", dst.display()))?;
        Ok((tw, th))
    }
}
