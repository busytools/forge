//! A painted frame as it leaves the host: a small header and encoded pixels.
//!
//! The wire form is `[profile u16][tab u16][seq u32][width u16][height u16]
//! [format u8][key u8][page_width u16][page_height u16][bytes]` in
//! little-endian, and [`crate::channel`] carries it with a length prefix. The
//! bytes stay encoded end to end: the host is the only encoder, and the
//! server relays them untouched.

/// How a frame's pixels are encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Lossy or lossless, decided by the frame's `key` flag.
    Webp,
}

impl Format {
    fn code(self) -> u8 {
        match self {
            Format::Webp => 1,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Format::Webp),
            _ => None,
        }
    }
}

/// The header's own length; the payload follows it.
pub const HEADER_LEN: usize = 18;

/// One encoded frame for one tab of one profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// The served profile's id, as the server assigned it.
    pub profile: u16,
    /// The profile's tab this frame belongs to.
    pub tab: u16,
    /// Monotonic per tab; a newer frame supersedes an older one.
    pub seq: u32,
    pub width: u16,
    pub height: u16,
    pub format: Format,
    /// A full-quality frame: the first of a surface, and every resize.
    pub key: bool,
    /// The page's own viewport, the space a gesture's point is sent in. **Not
    /// the frame's pixels divided by anything**: the raster between them is
    /// the host's, and the encoded scale may change it too.
    pub page_width: u16,
    pub page_height: u16,
    pub bytes: Vec<u8>,
}

impl Frame {
    /// The header and the payload, with no length prefix.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.bytes.len());
        out.extend_from_slice(&self.profile.to_le_bytes());
        out.extend_from_slice(&self.tab.to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.push(self.format.code());
        out.push(u8::from(self.key));
        out.extend_from_slice(&self.page_width.to_le_bytes());
        out.extend_from_slice(&self.page_height.to_le_bytes());
        out.extend_from_slice(&self.bytes);
        out
    }

    /// One encoded frame, header checked before any payload is trusted.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < HEADER_LEN {
            return Err(format!("a frame is at least {HEADER_LEN} bytes, got {}", bytes.len()));
        }
        let profile = u16::from_le_bytes([bytes[0], bytes[1]]);
        let tab = u16::from_le_bytes([bytes[2], bytes[3]]);
        let seq = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let width = u16::from_le_bytes([bytes[8], bytes[9]]);
        let height = u16::from_le_bytes([bytes[10], bytes[11]]);
        let format = Format::from_code(bytes[12])
            .ok_or_else(|| format!("unknown frame format {}", bytes[12]))?;
        let key = match bytes[13] {
            0 => false,
            1 => true,
            other => return Err(format!("the key flag is 0 or 1, got {other}")),
        };
        let page_width = u16::from_le_bytes([bytes[14], bytes[15]]);
        let page_height = u16::from_le_bytes([bytes[16], bytes[17]]);
        let payload = bytes[HEADER_LEN..].to_vec();
        if payload.is_empty() {
            return Err("a frame carries no encoded pixels".to_owned());
        }
        if width == 0 || height == 0 {
            return Err(format!("a frame has a size, got {width}x{height}"));
        }
        if page_width == 0 || page_height == 0 {
            return Err(format!(
                "a frame names the page it was laid out at, got {page_width}x{page_height}"
            ));
        }
        Ok(Frame {
            profile,
            tab,
            seq,
            width,
            height,
            format,
            key,
            page_width,
            page_height,
            bytes: payload,
        })
    }
}

/// One frame's encoder settings.
///
/// **A lossy frame takes the fastest effort; a key frame keeps libwebp's.**
/// `method` drives a different search on each path. On the lossy one, 0 sets
/// `RD_OPT_NONE`, drops the token buffer and zeroes the SNS weighting in the
/// quantiser matrices (`webp_enc.c`, `quant_enc.c`): a third of the CPU per
/// frame of a 2048x1112 window at 2x, at the same quality setting and about
/// 18% larger on the wire. On the lossless one, `vp8l_enc.c` reads 0 as
/// `low_effort`, which skips `AnalyzeEntropy` and coarsens `histo_bits` from
/// 3 to 7, and a flat page's key frame came out 69x the bytes and 2.4x the
/// time. A key frame fires on attach, pause-resume and every resize, and
/// `Sink::offer` keys on a size change, so a window drag emits one per
/// painted size.
#[cfg(target_os = "macos")]
fn config(quality: u8, key: bool) -> Option<webp::WebPConfig> {
    /// **The fastest effort libwebp offers, where the search is the cost and
    /// not the answer**: it is the lossy path only, for the reason above.
    const LOSSY_EFFORT: i32 = 0;
    let mut config = webp::WebPConfig::new().ok()?;
    config.lossless = i32::from(key);
    config.alpha_compression = i32::from(!key);
    config.quality = f32::from(quality);
    if !key {
        config.method = LOSSY_EFFORT;
    }
    Some(config)
}

/// Encode one BGRA view buffer.
///
/// **BGRA is what CEF paints and what the ring holds**; libwebp's own
/// layouts do not include it, so the pixels are swapped into RGBA once.
/// `key` frames are lossless (a surface's first frame and every resize);
/// the rest use the configured quality. `None` is an encoder refusal, which
/// is a frame not produced rather than a panicked paint callback.
#[cfg(target_os = "macos")]
pub fn encode_webp(
    bgra: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    key: bool,
) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let mut rgba = bgra.to_vec();
    for pixel in rgba.chunks_mut(4) {
        pixel.swap(0, 2);
    }
    let Some(config) = config(quality, key) else {
        eprintln!(
            "cef host: a frame was not encoded (event_name cef_frame_encode_failed, \
             {width}x{height}): libwebp refused the encoder config"
        );
        return None;
    };
    let encoder = webp::Encoder::from_rgba(&rgba, width, height);
    match encoder.encode_advanced(&config) {
        Ok(memory) => Some(memory.to_vec()),
        Err(why) => {
            eprintln!(
                "cef host: a frame was not encoded (event_name cef_frame_encode_failed, \
                 {width}x{height}): {why:?}"
            );
            None
        }
    }
}

/// One encoded frame not yet written: the worker waits out the interval's
/// remainder before writing it.
#[cfg(target_os = "macos")]
pub struct PreparedFrame {
    width: u16,
    height: u16,
    page_width: u16,
    page_height: u16,
    key: bool,
    bytes: Vec<u8>,
}

/// The host's paint-to-wire path: encode one paint and write it to the
/// profile's socket.
///
/// **The configured rate is a floor between sends, not this sink's drop.**
/// The worker encodes the newest paint, waits out the interval still owed
/// since the last send ([`Sink::interval_remaining`], which already counts
/// the time encoding took), then writes the frame, so a 60 Hz paint cadence
/// costs one encoder run per interval and the last state of a burst is never
/// lost. A frame a slow reader cannot take is dropped whole and the surface
/// is served by the next one.
#[cfg(target_os = "macos")]
pub struct Sink {
    profile: u16,
    tab: u16,
    path: std::path::PathBuf,
    fps: u16,
    quality: u8,
    stream: Option<std::os::unix::net::UnixStream>,
    last_attempt: Option<std::time::Instant>,
    last_sent: Option<std::time::Instant>,
    size: Option<(u32, u32)>,
    seq: u32,
    logged_failure: bool,
    /// Set by [`Sink::force_key`]: the next sent frame is full quality.
    forced_key: bool,
    /// While set, paints are counted but nothing is encoded or written.
    paused: bool,
}

#[cfg(target_os = "macos")]
impl Sink {
    pub fn new(profile: u16, tab: u16, path: std::path::PathBuf, fps: u16, quality: u8) -> Self {
        Self {
            profile,
            tab,
            path,
            fps: fps.clamp(1, 120),
            quality: quality.min(100),
            stream: None,
            last_attempt: None,
            last_sent: None,
            size: None,
            seq: 0,
            logged_failure: false,
            forced_key: false,
            paused: false,
        }
    }

    /// Ask for a full-quality frame on the next paint: a viewer has attached,
    /// and its first draw is the crisp one.
    pub fn force_key(&mut self) {
        self.forced_key = true;
    }

    /// Offer one packet of the page's audio.
    ///
    /// **No rate limit and no encode**: the samples are already the wire's
    /// own, and audio is a clock of its own rather than a repaint. A paused
    /// viewer is silent, the same rule frames follow.
    pub fn offer_audio(&mut self, audio: &crate::channel::Audio) {
        if self.paused {
            return;
        }
        if self.stream.is_none() && !self.reconnect() {
            return;
        }
        if let Some(stream) = self.stream.as_mut()
            && let Err(why) = crate::channel::write_audio(stream, audio)
        {
            eprintln!(
                "cef host: an audio packet was not written (event_name \
                 cef_audio_write_failed, profile {}): {why}",
                self.profile
            );
            // The connection is dropped; the next packet reconnects.
            self.stream = None;
        }
    }

    /// Pause or resume encoding. **Resuming asks for a key frame**: frames
    /// that changed while nobody watched are not a delta's to describe.
    pub fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.paused = paused;
        if !paused {
            self.forced_key = true;
        }
    }

    /// How long the configured frame interval still owes, since the last
    /// frame was written. **The worker waits this out after encoding the
    /// newest paint and before writing it**, so the time encoding took counts
    /// against the interval; the sink itself never drops a frame for arriving
    /// early.
    pub fn interval_remaining(&self) -> std::time::Duration {
        self.interval_remaining_at(std::time::Instant::now())
    }

    /// [`Self::interval_remaining`] at a fixed moment, which is what the
    /// tests pin the arithmetic against.
    fn interval_remaining_at(&self, now: std::time::Instant) -> std::time::Duration {
        let interval = std::time::Duration::from_millis(1000 / u64::from(self.fps));
        self.last_sent.map_or(std::time::Duration::ZERO, |last| {
            interval.saturating_sub(now.saturating_duration_since(last))
        })
    }

    /// Offer one painted view at the configured rate: encode it, wait out the
    /// interval still owed since the last write, then write it. `now` is read
    /// after the encode and `sleep` takes the wait, so both the order and the
    /// arithmetic can be driven by a deterministic clock in tests.
    pub fn offer_paced(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        page: (u32, u32),
        now: impl FnOnce() -> std::time::Instant,
        sleep: impl FnOnce(std::time::Duration),
    ) {
        let Some(prepared) = self.prepare(bgra, width, height, page) else {
            return;
        };
        let wait = self.interval_remaining_at(now());
        if !wait.is_zero() {
            sleep(wait);
        }
        self.write_prepared(prepared);
    }

    /// Encode and write one painted view at once, without waiting the
    /// interval's remainder; tests use it to pin the sink's encode/write
    /// contract, and the frame worker uses [`Self::offer_paced`]. `page` is
    /// the viewport that paint was laid out at.
    #[cfg(test)]
    pub fn offer(&mut self, bgra: &[u8], width: u32, height: u32, page: (u32, u32)) {
        if let Some(prepared) = self.prepare(bgra, width, height, page) {
            self.write_prepared(prepared);
        }
    }

    /// Encode one painted view without writing it, so the worker can wait the
    /// interval's remainder before the write starts the next interval.
    fn prepare(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        page: (u32, u32),
    ) -> Option<PreparedFrame> {
        // **Nobody is watching: paint, but do not encode.** The paint itself
        // is CEF's and still happens; this is the WebP cost a viewer pays
        // for and an unwatched host does not.
        if self.paused {
            return None;
        }
        // **A key frame is never coalesced away**: a resize or an attach is
        // the one paint the viewer cannot get from a later delta.
        let key = self.forced_key || self.size != Some((width, height));
        if self.stream.is_none() && !self.reconnect() {
            return None;
        }
        let bytes = encode_webp(bgra, width, height, self.quality, key)?;
        let (Ok(width16), Ok(height16)) = (u16::try_from(width), u16::try_from(height)) else {
            return None;
        };
        let (Ok(page_width), Ok(page_height)) =
            (u16::try_from(page.0.max(1)), u16::try_from(page.1.max(1)))
        else {
            return None;
        };
        Some(PreparedFrame {
            width: width16,
            height: height16,
            page_width,
            page_height,
            key,
            bytes,
        })
    }

    /// Write a frame prepared by [`Self::prepare`], advancing the sequence
    /// and starting the configured interval from this write.
    fn write_prepared(&mut self, prepared: PreparedFrame) {
        let frame = Frame {
            profile: self.profile,
            tab: self.tab,
            seq: self.seq,
            width: prepared.width,
            height: prepared.height,
            format: Format::Webp,
            key: prepared.key,
            page_width: prepared.page_width,
            page_height: prepared.page_height,
            bytes: prepared.bytes,
        };
        if let Some(stream) = self.stream.as_mut() {
            match crate::channel::write(stream, &frame) {
                Ok(()) => {
                    self.seq = self.seq.wrapping_add(1);
                    self.last_sent = Some(std::time::Instant::now());
                    self.size = Some((u32::from(prepared.width), u32::from(prepared.height)));
                    self.logged_failure = false;
                    self.forced_key = false;
                }
                Err(why) => {
                    // **A reader that cannot take a frame is not the paint
                    // path's problem.** The connection is dropped and the
                    // next interval tries again; the frame is superseded by
                    // the one after it, which carries the whole page.
                    if !self.logged_failure {
                        eprintln!(
                            "cef host: a frame was dropped (event_name cef_frame_dropped, \
                             profile {}): {why}",
                            self.profile
                        );
                        self.logged_failure = true;
                    }
                    self.stream = None;
                }
            }
        }
    }

    /// A connection at most once a second, so a service that has not taken
    /// the socket yet costs the paint path nothing but a failed syscall.
    fn reconnect(&mut self) -> bool {
        let now = std::time::Instant::now();
        if self.last_attempt.is_some_and(|last| now.duration_since(last) < ONE_SECOND) {
            return false;
        }
        self.last_attempt = Some(now);
        match crate::channel::connect(&self.path) {
            Ok(stream) => {
                self.stream = Some(stream);
                self.logged_failure = false;
                true
            }
            Err(why) => {
                if !self.logged_failure {
                    eprintln!(
                        "cef host: the frame socket is not taken yet (event_name \
                         cef_frames_unconnected, profile {}): {why}",
                        self.profile
                    );
                    self.logged_failure = true;
                }
                false
            }
        }
    }
}

#[cfg(target_os = "macos")]
const ONE_SECOND: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(test)]
mod tests {
    use super::{Format, Frame, HEADER_LEN};

    fn frame(seq: u32, profile: u16) -> Frame {
        Frame {
            profile,
            tab: 1,
            seq,
            width: 800,
            height: 600,
            format: Format::Webp,
            key: seq == 0,
            page_width: 400,
            page_height: 300,
            bytes: vec![1, 2, 3, 4],
        }
    }

    /// **The wire form round-trips, field for field.** A header placed at
    /// the wrong offset draws shifted rows or another profile's page.
    #[test]
    fn a_frame_round_trips_with_its_header() {
        let original = frame(7, 3);
        let bytes = original.encode();
        assert_eq!(bytes.len(), HEADER_LEN + original.bytes.len());
        assert_eq!(Frame::decode(&bytes), Ok(original));
    }

    /// **The profile and the tab are both on the wire.** A host serves one
    /// profile's tabs, and a frame that lost its tab drew on the wrong one.
    #[test]
    fn a_frame_names_its_profile_and_its_tab() {
        let frame = Frame {
            profile: 3,
            tab: 7,
            seq: 9,
            width: 800,
            height: 600,
            format: Format::Webp,
            key: true,
            page_width: 400,
            page_height: 300,
            bytes: vec![1, 2, 3],
        };
        let encoded = frame.encode();
        assert_eq!(u16::from_le_bytes([encoded[0], encoded[1]]), 3);
        assert_eq!(u16::from_le_bytes([encoded[2], encoded[3]]), 7);
        assert_eq!(Frame::decode(&encoded).expect("a frame decodes"), frame);

        let mut old = encoded.clone();
        old[2..4].copy_from_slice(&0_u16.to_le_bytes());
        old.truncate(12);
        assert_eq!(
            Frame::decode(&old).expect_err("a short header is refused"),
            "a frame is at least 18 bytes, got 12",
        );
    }

    /// **The page's own viewport crosses beside the frame's pixels**, and
    /// the two are not the same number: a viewer maps a gesture through the
    /// page, so a header that carried only the pixels left every click on a
    /// rescaled or letterboxed picture at the wrong point.
    #[test]
    fn a_frame_names_the_page_its_pixels_were_painted_from() {
        let mut frame = frame(1, 0);
        frame.width = 2560;
        frame.height = 1440;
        frame.page_width = 1280;
        frame.page_height = 720;
        let encoded = frame.encode();
        assert_eq!(u16::from_le_bytes([encoded[14], encoded[15]]), 1280, "the header's page width");
        assert_eq!(u16::from_le_bytes([encoded[16], encoded[17]]), 720, "and its height");
        let read = Frame::decode(&encoded).expect("a frame decodes");
        assert_eq!((read.page_width, read.page_height), (1280, 720));
        assert_eq!((read.width, read.height), (2560, 1440), "and its pixels are their own");

        let mut unnamed = encoded.clone();
        unnamed[14..16].copy_from_slice(&0_u16.to_le_bytes());
        assert_eq!(
            Frame::decode(&unnamed).expect_err("a frame with no page is refused"),
            "a frame names the page it was laid out at, got 0x720",
        );
    }

    /// **A frame the header cannot describe is refused, not read.** The
    /// negative control is the control: a truncated buffer and an unknown
    /// format byte must not decode into something plausible.
    #[test]
    fn a_frame_that_does_not_fit_its_header_is_refused() {
        let whole = frame(1, 0).encode();
        assert!(Frame::decode(&whole[..HEADER_LEN - 1]).is_err(), "a short header");
        assert!(Frame::decode(&whole[..HEADER_LEN]).is_err(), "no pixels");
        let mut unknown = whole.clone();
        unknown[12] = 9;
        assert!(Frame::decode(&unknown).is_err(), "an unknown format");
        let mut flag = whole;
        flag[13] = 2;
        assert!(Frame::decode(&flag).is_err(), "a key flag that is not a flag");
    }

    /// **The configured interval is measured from the last send, so the time
    /// an encode took counts against it.** A worker that waited the whole
    /// interval *before* encoding added encode time to every frame: at
    /// 2880x1656 a 33 ms interval plus ~40 ms of encode gave 75 ms frames.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_encode_inside_the_interval_waits_only_its_remainder() {
        use std::time::{Duration, Instant};
        let path = std::env::temp_dir().join("forge-sink-interval-never-bound.sock");
        let mut sink = super::Sink::new(1, 1, path, 30, 80);
        assert_eq!(sink.interval_remaining(), Duration::ZERO, "no send yet, no wait");
        let now = Instant::now();
        sink.last_sent = Some(now.checked_sub(Duration::from_millis(20)).expect("a past instant"));
        assert_eq!(
            sink.interval_remaining_at(now),
            Duration::from_millis(13),
            "the 20 ms spent encoding already counts against the 33 ms interval",
        );
    }

    /// **An encode that outran the interval owes no wait.** The next frame
    /// goes as soon as it is encoded instead of sleeping a whole interval
    /// after an already slow frame.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_encode_that_outruns_the_interval_owes_no_wait() {
        use std::time::{Duration, Instant};
        let path = std::env::temp_dir().join("forge-sink-interval-never-bound2.sock");
        let mut sink = super::Sink::new(1, 1, path, 30, 80);
        let now = Instant::now();
        sink.last_sent = Some(now.checked_sub(Duration::from_millis(50)).expect("a past instant"));
        assert_eq!(sink.interval_remaining_at(now), Duration::ZERO);
    }

    /// **Preparing a frame does not send it or advance the interval**; the
    /// write does both, so the worker can wait the remainder in between.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_prepared_frame_waits_for_its_write_to_count() {
        let dir = std::env::temp_dir().join(format!("forge-sink-prepare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let path = dir.join("frames.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("a listener");
        listener.set_nonblocking(true).expect("a non-blocking listener");
        let bgra = [255_u8, 0, 0, 255, 0, 0, 255, 255];
        let mut sink = super::Sink::new(1, 1, path.clone(), 120, 80);
        let prepared = sink.prepare(&bgra, 2, 1, (1, 1)).expect("a prepared frame");
        assert!(sink.last_sent.is_none(), "preparing writes nothing and starts no interval");
        assert_eq!(sink.seq, 0, "and it does not advance the sequence");
        sink.write_prepared(prepared);
        let (mut stream, _) = listener.accept().expect("the prepared frame arrives");
        stream.set_read_timeout(Some(super::ONE_SECOND)).expect("a read bound");
        let crate::channel::Reception::Frame(frame) =
            crate::channel::read(&mut stream).expect("a frame")
        else {
            panic!("a prepared frame decodes");
        };
        assert_eq!((frame.width, frame.height), (2, 1));
        assert!(sink.last_sent.is_some(), "the write started the interval");
        std::fs::remove_dir_all(&dir).expect("the temp dir goes");
    }

    /// **The worker encodes before it waits, and the wait is measured from
    /// the end of the encode**: the clock is read after encoding and only the
    /// interval's remainder is slept. The fake clock reports the encode's
    /// finish 20 ms after the last send inside a 33 ms interval, and the
    /// socket is still empty when the sleep starts.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_paced_offer_waits_from_the_end_of_its_encode() {
        use std::time::{Duration, Instant};
        let dir = std::env::temp_dir().join(format!("forge-sink-paced-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let path = dir.join("frames.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("a listener");
        listener.set_nonblocking(true).expect("a non-blocking listener");
        let bgra = [255_u8, 0, 0, 255, 0, 0, 255, 255];
        let mut sink = super::Sink::new(1, 1, path.clone(), 30, 80);
        let start = Instant::now();
        sink.last_sent = Some(start);
        let mut readings = 0_u8;
        let mut slept = None;
        let accepted = std::cell::Cell::new(None);
        let encoded_at = start.checked_add(Duration::from_millis(20)).expect("a future instant");
        sink.offer_paced(
            &bgra,
            2,
            1,
            (1, 1),
            || {
                let (stream, _) = listener.accept().expect("the encode ran before the clock read");
                accepted.set(Some(stream));
                readings = readings.saturating_add(1);
                encoded_at
            },
            |wait| {
                slept = Some(wait);
                let mut stream = accepted.take().expect("prepare opens the connection");
                stream.set_read_timeout(Some(Duration::from_millis(20))).expect("a probe bound");
                let mut probe = [0_u8; 1];
                assert!(
                    std::io::Read::read(&mut stream, &mut probe).is_err(),
                    "no frame byte is written before the wait",
                );
                accepted.set(Some(stream));
            },
        );
        assert_eq!(
            slept,
            Some(Duration::from_millis(13)),
            "20 ms of encode counts against the 33 ms interval",
        );
        assert_eq!(readings, 1, "the wait clock is read once, after the encode");
        assert!(sink.last_sent.is_some_and(|last| last >= start), "the write stamped the send");
        let mut stream = accepted.take().expect("the wait saw the open connection");
        stream.set_read_timeout(Some(super::ONE_SECOND)).expect("a read bound");
        let crate::channel::Reception::Frame(frame) =
            crate::channel::read(&mut stream).expect("a frame")
        else {
            panic!("a paced frame decodes");
        };
        assert_eq!((frame.width, frame.height), (2, 1));
        std::fs::remove_dir_all(&dir).expect("the temp dir goes");
    }

    /// **An unwatched host paints but does not encode.** The paused sink
    /// writes nothing; unpausing sends one key frame, because frames that
    /// changed while nobody watched are not a delta's to describe.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_paused_sink_writes_nothing_and_resumes_with_a_key_frame() {
        let dir = std::env::temp_dir().join(format!("forge-sink-pause-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let path = dir.join("frames.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("a listener");
        let bgra = [255_u8, 0, 0, 255, 0, 0, 255, 255];

        let mut sink = super::Sink::new(1, 1, path.clone(), 120, 80);
        sink.set_paused(true);
        sink.offer(&bgra, 2, 1, (1, 1));
        listener.set_nonblocking(true).expect("a non-blocking listener");
        assert!(listener.accept().is_err(), "a paused sink writes no frame");

        sink.set_paused(false);
        sink.offer(&bgra, 2, 1, (1, 1));
        let (mut stream, _) = listener.accept().expect("a frame connection");
        stream.set_read_timeout(Some(super::ONE_SECOND)).expect("a read bound");
        let crate::channel::Reception::Frame(frame) =
            crate::channel::read(&mut stream).expect("a frame")
        else {
            panic!("a resumed sink sends a frame");
        };
        assert!(frame.key, "the first frame after a pause is a key frame");
        std::fs::remove_dir_all(&dir).expect("the temp dir goes");
    }

    /// **The sink never drops a frame, and a resize is a key frame.** The
    /// configured rate is the worker's wait; a sink that ate the newest paint
    /// left the viewer on a state no later paint repaired.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_sink_writes_every_frame_and_a_resize_is_a_key() {
        let dir = std::env::temp_dir().join(format!("forge-sink-resize-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let path = dir.join("frames.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("a listener");
        let two = [255_u8, 0, 0, 255, 0, 0, 255, 255];
        let four = [1_u8; 16];

        // One frame a second, so every frame after the first is well inside
        // the interval and would have been dropped by the old rate limit.
        let mut sink = super::Sink::new(1, 1, path.clone(), 1, 80);
        sink.offer(&two, 2, 1, (1, 1));
        let (mut stream, _) = listener.accept().expect("the first connection");
        stream.set_read_timeout(Some(super::ONE_SECOND)).expect("a read bound");
        let crate::channel::Reception::Frame(first) =
            crate::channel::read(&mut stream).expect("the first frame")
        else {
            panic!("a painted frame arrives");
        };
        assert_eq!((first.width, first.height), (2, 1));

        sink.offer(&four, 4, 1, (2, 1));
        let crate::channel::Reception::Frame(resized) =
            crate::channel::read(&mut stream).expect("the resized frame")
        else {
            panic!("a resize sends inside the interval");
        };
        assert_eq!((resized.width, resized.height), (4, 1));
        assert!(resized.key, "and the resize is a key frame");

        sink.offer(&four, 4, 1, (2, 1));
        assert!(
            matches!(
                crate::channel::read(&mut stream).expect("a same-size frame"),
                crate::channel::Reception::Frame(_)
            ),
            "a same-size frame inside the interval is written, not dropped"
        );
        std::fs::remove_dir_all(&dir).expect("the temp dir goes");
    }

    /// **A lossy frame takes the fastest effort; a key frame keeps
    /// libwebp's.** `method` 0 on the LOSSLESS path is `low_effort`
    /// (`vp8l_enc.c`): it skips `AnalyzeEntropy` and coarsens `histo_bits`,
    /// which made a flat page's key frame 69x the bytes at 2.4x the time.
    /// **`quality` is not a lossy-only setting**: on VP8L it drives the
    /// hash-chain search, so a key frame keeps it too.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_lossy_frame_takes_the_fastest_effort_and_a_key_frame_does_not() {
        // A quality libwebp does not default to, so an assignment deleted by
        // accident cannot pass on the sampled default.
        let lossy = super::config(83, false).expect("a config");
        assert_eq!(lossy.method, 0, "a lossy frame takes the fastest effort");
        assert_eq!(lossy.quality, 83.0, "the configured quality is the one encoded");
        assert_eq!(lossy.lossless, 0, "a frame between key frames is lossy");
        assert_eq!(lossy.alpha_compression, 1, "a lossy frame compresses alpha, as it always did");
        let key = super::config(83, true).expect("a config");
        let libwebp = webp::WebPConfig::new().expect("a config");
        assert_eq!(key.lossless, 1, "a surface's first frame is lossless");
        assert_eq!(key.method, libwebp.method, "a key frame keeps libwebp's default effort");
        assert_eq!(
            key.quality, 83.0,
            "a key frame keeps the configured quality: VP8L searches on it"
        );
        // VP8L codes the whole ARGB, so this is the crate's own legacy
        // setting rather than a decision: it is what `encode_simple` gave a
        // lossless frame, and the key-frame bytes stay identical to it.
        assert_eq!(
            key.alpha_compression, 0,
            "a lossless frame keeps encode_simple's alpha setting"
        );
    }

    /// **A painted BGRA buffer becomes a WebP a decoder would recognise, and
    /// a lossy frame is the fast-effort encode.** The channel between two
    /// profiles is only bytes, so this pins the encoder's own output shape:
    /// RIFF/WebP, and libwebp's `VP8`/`VP8L` chunk for the lossy and
    /// lossless cases.
    ///
    /// **The oracle is the whole point.** `encode_webp`'s lossy branch is
    /// one call, and reverting it to `encode_simple` - what a conflict
    /// resolution or a "lossy needs no custom config" tidy writes - would
    /// restore the 200 ms lag with every other test green. The control below
    /// first proves the two efforts disagree on this buffer, so the equality
    /// after it can fail.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_bgra_view_encodes_to_webp() {
        // A structured view: flat blocks, a colour shift per channel and
        // bright rows. **Not the two-pixel pair**: the two efforts can emit
        // identical bytes on a buffer that small, which would make the
        // oracle blind.
        const WIDTH: u32 = 128;
        const HEIGHT: u32 = 80;
        let mut bgra = vec![0_u8; (WIDTH * HEIGHT * 4) as usize];
        for (at, pixel) in bgra.chunks_mut(4).enumerate() {
            let x = u32::try_from(at).expect("an index") % WIDTH;
            let y = u32::try_from(at).expect("an index") / WIDTH;
            let base = if (x / 8 + y / 8).is_multiple_of(2) { 24 } else { 220 };
            let value = if y.is_multiple_of(7) { 40 } else { base };
            pixel[0] = value;
            pixel[1] = value / 2;
            pixel[2] = 255 - value;
            pixel[3] = 255;
        }
        let mut rgba = bgra.clone();
        for pixel in rgba.chunks_mut(4) {
            pixel.swap(0, 2);
        }
        // The reference, built here rather than from `config`, or a
        // `config` that still says "fast" would vouch for itself.
        let at_effort = |method: i32| {
            let mut reference = webp::WebPConfig::new().expect("a config");
            reference.lossless = 0;
            reference.alpha_compression = 1;
            reference.quality = 83.0;
            reference.method = method;
            webp::Encoder::from_rgba(&rgba, WIDTH, HEIGHT)
                .encode_advanced(&reference)
                .expect("a reference encode")
                .to_vec()
        };
        let fast = at_effort(0);
        let default = at_effort(4);
        // The control: an oracle that cannot tell the efforts apart proves
        // nothing, and libwebp is deterministic at thread_level 0. **Byte
        // lengths in the message, not the streams**: a failure here is read
        // by a person, and the streams are kilobytes each.
        assert!(
            fast != default,
            "the control: the efforts must disagree on this buffer, or the oracle is blind \
             ({} B fast, {} B default)",
            fast.len(),
            default.len(),
        );

        let lossy = super::encode_webp(&bgra, WIDTH, HEIGHT, 83, false).expect("a lossy frame");
        assert_eq!(&lossy[..4], b"RIFF");
        assert_eq!(&lossy[8..12], b"WEBP");
        assert!(lossy.windows(4).any(|window| window == b"VP8 "), "lossy uses VP8");
        assert!(
            lossy == fast,
            "the lossy frame is the fast-effort encode, not the default's \
             ({} B encoded, {} B fast, {} B default)",
            lossy.len(),
            fast.len(),
            default.len(),
        );

        let key = super::encode_webp(&bgra, WIDTH, HEIGHT, 83, true).expect("a key frame");
        assert!(key.windows(4).any(|window| window == b"VP8L"), "key frames are lossless");
        assert!(super::encode_webp(&bgra, 0, 1, 83, false).is_none(), "no view, no frame");
    }
}
