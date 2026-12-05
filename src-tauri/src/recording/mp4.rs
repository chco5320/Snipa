//! H.264 in MP4 through Media Foundation's sink writer, plus the hardware encoder probe.
//!
//! Frames go in as NV12, converted here from BGRA. NV12 has no bottom-up variant, so the
//! classic upside-down RGB32 pitfall cannot occur, and encoder MFTs (hardware ones included)
//! take it without an extra colour converter in the pipeline.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context};
use windows::core::{GUID, HSTRING, PWSTR};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::{
    eAVEncH264VProfile_High, CODECAPI_AVLowLatencyMode, IMFActivate, IMFAttributes, IMFByteStream, IMFMediaType, IMFSample, IMFSinkWriter,
    IMFSourceReader, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFCreateSourceReaderFromURL, MFMediaType_Video, MFNominalRange_16_235, MFShutdown,
    MFStartup, MFTEnumEx, MFTranscodeContainerType_MPEG4, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709,
    MFSTARTUP_FULL, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_FRIENDLY_NAME_Attribute, MFT_REGISTER_TYPE_INFO, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_TRANSCODE_CONTAINERTYPE, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};

use crate::imaging::Frame;

/// Media Foundation time unit: 100 ns.
pub(crate) const HNS_PER_SECOND: i64 = 10_000_000;

/// The H.264 encoders refuse very small pictures; smaller regions are centred on a black
/// canvas of at least this size.
pub(crate) const MIN_VIDEO_EDGE: u32 = 64;

/// COM and Media Foundation for the current thread, shut down again on drop.
pub(crate) struct MediaFoundation {
    uninitialize_com: bool,
}

impl MediaFoundation {
    pub(crate) fn start() -> anyhow::Result<Self> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            // A thread that is already a single-threaded apartment keeps its mode; Media
            // Foundation works there too, and that initialisation is not ours to undo.
            let uninitialize_com = hr.is_ok();
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                bail!("COM initialisation failed: {}", windows::core::Error::from(hr));
            }
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                if uninitialize_com {
                    CoUninitialize();
                }
                bail!("Media Foundation is unavailable: {e}");
            }
            Ok(Self { uninitialize_com })
        }
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            if self.uninitialize_com {
                CoUninitialize();
            }
        }
    }
}

/// A file in the temp folder that is deleted when the value drops.
pub(crate) struct TempFile(PathBuf);

impl TempFile {
    pub(crate) fn new(extension: &str) -> Self {
        Self(std::env::temp_dir().join(format!("snipa-{}.{extension}", uuid::Uuid::new_v4())))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn pack(high: u32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

fn video_type(subtype: &GUID, width: u32, height: u32, fps: u32) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        ty.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
        ty.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        // Screen content is sRGB; BT.709 limited range is what players assume for H.264.
        ty.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        ty.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        ty.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        ty.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        Ok(ty)
    }
}

/// A started H.264-in-MP4 sink writer fed with `input` samples.
struct H264Sink {
    writer: IMFSinkWriter,
    stream: u32,
    hardware: bool,
}

/// Open a sink writer at `path` for `width` x `height` H.264. With `allow_hardware` a hardware
/// encoder MFT is tried first; when it refuses the format, Microsoft's software encoder is used.
fn open_h264_sink(
    path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    input: &IMFMediaType,
    allow_hardware: bool,
) -> anyhow::Result<H264Sink> {
    let attempts: &[bool] = if allow_hardware { &[true, false] } else { &[false] };
    let mut last_error = None;
    for &hardware in attempts {
        let opened = (|| -> windows::core::Result<(IMFSinkWriter, u32)> {
            unsafe {
                let mut attributes: Option<IMFAttributes> = None;
                MFCreateAttributes(&mut attributes, 2)?;
                let attributes = attributes.ok_or_else(windows::core::Error::empty)?;
                attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, hardware as u32)?;
                attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
                let writer =
                    MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None::<&IMFByteStream>, &attributes)?;
                let output = video_type(&MFVideoFormat_H264, width, height, fps)?;
                output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps.max(1))?;
                output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
                let stream = writer.AddStream(&output)?;
                // Low-latency mode makes the software encoder follow the target bitrate from
                // the first frame; by default it spends several times the budget on the first
                // second of a busy clip (measured), which short recordings cannot win back.
                let mut tuning: Option<IMFAttributes> = None;
                MFCreateAttributes(&mut tuning, 1)?;
                let tuning = tuning.ok_or_else(windows::core::Error::empty)?;
                tuning.SetUINT32(&CODECAPI_AVLowLatencyMode, 1)?;
                writer.SetInputMediaType(stream, input, &tuning)?;
                writer.BeginWriting()?;
                Ok((writer, stream))
            }
        })();
        match opened {
            Ok((writer, stream)) => return Ok(H264Sink { writer, stream, hardware }),
            Err(e) => {
                tracing::debug!(hardware, error = %e, "H.264 sink writer setup failed");
                last_error = Some(e);
            }
        }
    }
    Err(anyhow!("could not start the H.264 encoder: {}", last_error.map(|e| e.to_string()).unwrap_or_default()))
}

/// Incremental MP4 writer: frames are encoded as they arrive, so a long recording never holds
/// more than one raw frame.
pub(crate) struct Mp4Writer {
    sink: H264Sink,
    width: u32,
    height: u32,
    nv12: Vec<u8>,
    frames: u32,
    // Declared last: the writer must be released before Media Foundation shuts down.
    _mf: MediaFoundation,
}

impl Mp4Writer {
    /// `width` and `height` must be even and at least [`MIN_VIDEO_EDGE`].
    pub(crate) fn create(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        allow_hardware: bool,
    ) -> anyhow::Result<Self> {
        if width % 2 != 0 || height % 2 != 0 || width < MIN_VIDEO_EDGE || height < MIN_VIDEO_EDGE {
            bail!("H.264 needs even dimensions of at least {MIN_VIDEO_EDGE} px, got {width}x{height}");
        }
        let fps = fps.clamp(1, 120);
        let mf = MediaFoundation::start()?;
        let input = video_type(&MFVideoFormat_NV12, width, height, fps).context("input media type")?;
        unsafe { input.SetUINT32(&MF_MT_DEFAULT_STRIDE, width) }.context("input media type")?;
        let sink = open_h264_sink(path, width, height, fps, bitrate_bps, &input, allow_hardware)?;
        Ok(Self { sink, width, height, nv12: Vec::new(), frames: 0, _mf: mf })
    }

    /// Whether a hardware encoder accepted the stream.
    pub(crate) fn hardware(&self) -> bool {
        self.sink.hardware
    }

    /// Append one frame shown from `time_hns` for `duration_hns`. The frame must have the
    /// writer's dimensions.
    pub(crate) fn write(&mut self, frame: &Frame, time_hns: i64, duration_hns: i64) -> anyhow::Result<()> {
        if frame.width != self.width || frame.height != self.height {
            bail!("frame is {}x{}, the video is {}x{}", frame.width, frame.height, self.width, self.height);
        }
        bgra_to_nv12(frame, &mut self.nv12);
        unsafe {
            let buffer = MFCreateMemoryBuffer(self.nv12.len() as u32).context("allocate sample buffer")?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None).context("lock sample buffer")?;
            // SAFETY: the buffer was created with exactly `nv12.len()` bytes of capacity.
            std::ptr::copy_nonoverlapping(self.nv12.as_ptr(), data, self.nv12.len());
            buffer.Unlock().context("unlock sample buffer")?;
            buffer.SetCurrentLength(self.nv12.len() as u32).context("set sample length")?;
            let sample: IMFSample = MFCreateSample().context("create sample")?;
            sample.AddBuffer(&buffer).context("attach sample buffer")?;
            sample.SetSampleTime(time_hns).context("set sample time")?;
            sample.SetSampleDuration(duration_hns.max(1)).context("set sample duration")?;
            self.sink.writer.WriteSample(self.sink.stream, &sample).context("encode frame")?;
        }
        self.frames += 1;
        Ok(())
    }

    /// Flush the encoder and write the MP4 index. Blocks until the file is complete.
    pub(crate) fn finish(self) -> anyhow::Result<()> {
        if self.frames == 0 {
            bail!("no frames were written");
        }
        unsafe { self.sink.writer.Finalize() }.context("finalise MP4")
    }
}

/// Re-encode the video at `source` to `target` at `bitrate_bps`, keeping its timing. With
/// `size` the picture is also scaled to that (even) width and height. Returns the output size.
pub(crate) fn transcode(
    source: &Path,
    target: &Path,
    fps: u32,
    bitrate_bps: u32,
    size: Option<(u32, u32)>,
    allow_hardware: bool,
) -> anyhow::Result<(u32, u32)> {
    let _mf = MediaFoundation::start()?;
    let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    unsafe {
        // The reader's video processor converts the decoder output to NV12 and does the scaling.
        let mut attributes: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attributes, 1).context("reader attributes")?;
        let attributes = attributes.ok_or_else(|| anyhow!("no attribute store"))?;
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1).context("reader attributes")?;
        let reader: IMFSourceReader =
            MFCreateSourceReaderFromURL(&HSTRING::from(source.as_os_str()), &attributes).context("open clip")?;
        let wanted = MFCreateMediaType().context("create media type")?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).context("media type")?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).context("media type")?;
        if let Some((width, height)) = size {
            wanted.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height)).context("media type")?;
            wanted.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).context("media type")?;
        }
        reader.SetCurrentMediaType(video, None, &wanted).context("select decoder output")?;
        // The reader's full type carries the real stride; giving exactly that to the writer
        // lets it read the decoded samples without any repacking here.
        let decoded = reader.GetCurrentMediaType(video).context("decoder output type")?;
        let packed = decoded.GetUINT64(&MF_MT_FRAME_SIZE).context("decoded frame size")?;
        let (width, height) = ((packed >> 32) as u32, packed as u32);
        let sink = open_h264_sink(target, width, height, fps.clamp(1, 120), bitrate_bps, &decoded, allow_hardware)?;
        let mut written = 0u32;
        loop {
            let mut flags = 0u32;
            let mut sample: Option<IMFSample> = None;
            reader.ReadSample(video, 0, None, Some(&mut flags), None, Some(&mut sample)).context("decode frame")?;
            if let Some(sample) = sample {
                sink.writer.WriteSample(sink.stream, &sample).context("encode frame")?;
                written += 1;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        if written == 0 {
            bail!("the clip contains no video frames");
        }
        sink.writer.Finalize().context("finalise MP4")?;
        Ok((width, height))
    }
}

/// BGRA to NV12 (BT.709, limited range). `frame` must have even dimensions.
pub(crate) fn bgra_to_nv12(frame: &Frame, out: &mut Vec<u8>) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    out.clear();
    out.resize(w * h * 3 / 2, 0);
    let (luma, chroma) = out.split_at_mut(w * h);
    let stride = w * 4;
    let y_of = |px: &[u8]| -> u8 { (((47 * px[2] as i32 + 157 * px[1] as i32 + 16 * px[0] as i32 + 128) >> 8) + 16) as u8 };
    for (row, (src, dst)) in frame.bgra.chunks_exact(stride).zip(luma.chunks_exact_mut(w)).enumerate() {
        for (px, y) in src.chunks_exact(4).zip(dst.iter_mut()) {
            *y = y_of(px);
        }
        if row % 2 == 1 {
            continue;
        }
        // Chroma is sampled once per 2x2 block, from the block's average colour.
        let below = &frame.bgra[(row + 1) * stride..(row + 2) * stride];
        let uv = &mut chroma[(row / 2) * w..(row / 2 + 1) * w];
        for ((top, bottom), uv) in src.chunks_exact(8).zip(below.chunks_exact(8)).zip(uv.chunks_exact_mut(2)) {
            let sum = |c: usize| (top[c] as i32 + top[c + 4] as i32 + bottom[c] as i32 + bottom[c + 4] as i32 + 2) >> 2;
            let (b, g, r) = (sum(0), sum(1), sum(2));
            uv[0] = (((-26 * r - 86 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            uv[1] = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
}

/// Friendly names of the hardware encoder MFTs that produce `subtype`.
fn hardware_encoders(subtype: GUID) -> Vec<String> {
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
    let mut names = Vec::new();
    unsafe {
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
        if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, None, Some(&output), &mut activates, &mut count).is_err()
            || activates.is_null()
        {
            return names;
        }
        for i in 0..count as usize {
            // SAFETY: `MFTEnumEx` returned `count` initialised interface pointers; reading each
            // one out transfers its reference to us, and the array itself is freed below.
            let Some(activate) = activates.add(i).read() else { continue };
            let mut name = PWSTR::null();
            let mut length = 0u32;
            if activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut length).is_ok() && !name.is_null() {
                names.push(name.to_string().unwrap_or_default());
                CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
            } else {
                names.push(String::new());
            }
        }
        CoTaskMemFree(Some(activates as *const core::ffi::c_void));
    }
    names
}

/// The hardware H.264 or HEVC encoder MFTs Windows lists on this machine.
pub(crate) fn probe_hardware_encoders() -> Vec<String> {
    let Ok(_mf) = MediaFoundation::start() else { return Vec::new() };
    let mut names = hardware_encoders(MFVideoFormat_H264);
    names.extend(hardware_encoders(MFVideoFormat_HEVC));
    names
}
