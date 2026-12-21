//! Frame-based editing of a compressed second track (AC-3, E-AC-3, AAC-LC): the frame grid of the source, parsers
//! for the frame headers, and the plan of which output frames are copied unchanged and which are re-encoded.
//!
//! Output frame `m` covers the timeline `[m * d, (m + 1) * d)` (`d` is the frame duration). With the segment offset
//! `off` it reads the source at `u = t + off`, so it is a copy of source frame `n` exactly when
//! `m * d + off == boundary(n)`, which is a whole number of frames (a multiple of `d` plus the grid's phase) away.
//!
//! The decoded samples of the second track (see `source.rs`) start with the first sample the decoder outputs, which
//! is time `u = 0`. The first packet starts `skip_samples` (ffprobe's "Skip Samples" side data: AAC priming in MP4,
//! the encoder delay of AC-3 in Matroska) before that, so the grid's phase is `-skip_samples mod frame`. The packets'
//! own times cannot be used for it: Matroska rounds them to milliseconds. Without skip samples the phase is
//! `(first_pts - start_time) mod d`, which is 0 for every file seen.

use crate::cut::Edit;
use crate::ffmpeg::{self, AudioStream, Tools};
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;

/// How many frames before a discontinuity (two copied frames that are not neighbours in the source) are re-encoded
/// as a safety net: the frame before a jump reaches into the audio after it, which is not what the source has there.
pub const JOIN_MARGIN: usize = 1;

/// The sample rates ffmpeg's AC-3 and E-AC-3 encoders can write.
const DOLBY_RATES: [u32; 3] = [48000, 44100, 32000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameCodec {
    Ac3,
    Eac3,
    Aac,
}

impl FrameCodec {
    /// From ffprobe's codec name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "ac3" => Some(Self::Ac3),
            "eac3" => Some(Self::Eac3),
            "aac" => Some(Self::Aac),
            _ => None,
        }
    }

    /// File extension of the raw stream.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Ac3 => "ac3",
            Self::Eac3 => "eac3",
            Self::Aac => "aac",
        }
    }

    /// How far a frame's decoded audio reaches past its own slot into the next one (the overlap of the MDCT window,
    /// measured with `the_overlap_of_a_splice_is_what_overlap_samples_says`): one block of 256 samples for AC-3 and
    /// E-AC-3, half a long window (1024 samples, a whole frame) for AAC-LC.
    pub fn overlap_samples(self) -> u32 {
        match self {
            Self::Ac3 | Self::Eac3 => 256,
            Self::Aac => 1024,
        }
    }

    /// ffmpeg's name of the raw stream's muxer.
    pub fn muxer(self) -> &'static str {
        match self {
            Self::Ac3 => "ac3",
            Self::Eac3 => "eac3",
            Self::Aac => "adts",
        }
    }
}

/// Where the frames of the second track are, in source time `u`.
///
/// Note: the first frame of a raw AAC stream has no predecessor, so its first 1024 decoded samples are only
/// half-reconstructed (any ADTS stream without priming behaves so; AC-3 and E-AC-3 only differ in the first block).
/// The export has to take care of that.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameGrid {
    pub codec: FrameCodec,
    pub rate: u32,
    /// Samples per frame.
    pub samples: u32,
    /// Source time `u` of a frame boundary, in `[0, duration)`.
    pub phase: f64,
    /// How many frames of the stream start before `u = 0` (the decoder skips part or all of them: priming, encoder
    /// delay). The frame that starts at `boundary(n)` is frame `n + lead` of the stream (as `split_frames` lists it).
    pub lead: usize,
}

impl FrameGrid {
    /// Length of a frame in seconds.
    pub fn duration(&self) -> f64 {
        self.samples as f64 / self.rate as f64
    }

    /// The nearest frame boundary (`phase + n * duration`).
    pub fn snap_u(&self, u: f64) -> f64 {
        let d = self.duration();
        self.phase + ((u - self.phase) / d).round() * d
    }

    /// Index of the frame `u` is in (floor; a boundary belongs to the frame that starts there).
    #[allow(dead_code)] // only the tests use it
    pub fn frame_at_u(&self, u: f64) -> i64 {
        ((u - self.phase) / self.duration() + 1e-9).floor() as i64
    }

    /// Start of frame `n` in `u`.
    pub fn boundary(&self, n: i64) -> f64 {
        self.phase + n as f64 * self.duration()
    }

    /// The nearest offset at which output frames are copies of source frames (`off == phase` modulo a frame).
    pub fn snap_offset(&self, off: f64) -> f64 {
        self.snap_u(off)
    }

    /// Whether `off` is within half a sample of such an offset.
    pub fn aligned_offset(&self, off: f64) -> bool {
        (off - self.snap_offset(off)).abs() <= 0.5 / self.rate as f64
    }
}

// ------------------------------------------------------------------------------------------------ bit reader

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// The next `n` (at most 32) bits, MSB first.
    fn get(&mut self, n: u32) -> Option<u32> {
        if self.pos + n as usize > self.data.len() * 8 {
            return None;
        }
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | ((self.data[self.pos >> 3] >> (7 - (self.pos & 7))) & 1) as u32;
            self.pos += 1;
        }
        Some(v)
    }

    fn u8(&mut self, n: u32) -> Option<u8> {
        self.get(n).map(|v| v as u8)
    }

    fn flag(&mut self) -> Option<bool> {
        self.get(1).map(|v| v == 1)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        if self.pos + n > self.data.len() * 8 {
            return None;
        }
        self.pos += n;
        Some(())
    }

    /// `Some(value)` of `n` bits if the flag bit is set.
    fn opt(&mut self, n: u32) -> Option<Option<u8>> {
        if self.flag()? { Some(Some(self.u8(n)?)) } else { Some(None) }
    }
}

// ------------------------------------------------------------------------------------------------ AC-3 / E-AC-3

/// Every field of the bit stream information of an AC-3 or E-AC-3 syncframe (ATSC A/52:2018, clause 5 and Annex E;
/// the alternate bit stream syntax of bsid 6 is Annex D). `Option` fields are absent when the bit stream does not
/// have them (a flag is clear or the syntax does not have the field for this acmod / stream type).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DolbyHeader {
    pub eac3: bool,
    pub bsid: u8,
    pub fscod: u8,
    /// E-AC-3 with fscod 3: the reduced sample rate code.
    pub fscod2: Option<u8>,
    pub sample_rate: u32,
    /// Size of the syncframe in bytes.
    pub frame_len: usize,
    /// Samples per channel in the syncframe.
    pub samples: u32,
    /// AC-3: frame size code, and the bit rate it means (kbit/s).
    pub frmsizecod: Option<u8>,
    pub bitrate_kbps: Option<u32>,
    /// E-AC-3: stream type (0 independent, 1 dependent, 2 AC-3 converted), substream id, frame size in words - 1.
    pub strmtyp: Option<u8>,
    pub substreamid: Option<u8>,
    pub frmsiz: Option<u16>,
    /// E-AC-3: 0..=3 for 1, 2, 3, 6 blocks (always 3 with fscod 3).
    pub numblkscod: Option<u8>,
    /// E-AC-3 dependent substream: the custom channel map.
    pub chanmap: Option<u16>,
    pub bsmod: Option<u8>,
    pub acmod: u8,
    pub lfeon: bool,
    pub cmixlev: Option<u8>,
    pub surmixlev: Option<u8>,
    pub dsurmod: Option<u8>,
    pub dialnorm: u8,
    pub compre: bool,
    pub compr: Option<u8>,
    pub langcod: Option<u8>,
    /// Whether the audio production information is present (then `mixlevel` and `roomtyp` are).
    pub audprodie: bool,
    pub mixlevel: Option<u8>,
    pub roomtyp: Option<u8>,
    /// Second set of a dual mono stream (acmod 0).
    pub dialnorm2: Option<u8>,
    pub compr2: Option<u8>,
    pub langcod2: Option<u8>,
    pub mixlevel2: Option<u8>,
    pub roomtyp2: Option<u8>,
    pub copyrightb: Option<bool>,
    pub origbs: Option<bool>,
    /// AC-3 (not bsid 6): time codes.
    pub timecod1: Option<u16>,
    pub timecod2: Option<u16>,
    /// AC-3 bsid 6 (xbsi1, xbsi2) and E-AC-3 (mixing and information metadata).
    pub dmixmod: Option<u8>,
    pub ltrtcmixlev: Option<u8>,
    pub ltrtsurmixlev: Option<u8>,
    pub lorocmixlev: Option<u8>,
    pub lorosurmixlev: Option<u8>,
    pub dsurexmod: Option<u8>,
    pub dheadphonmod: Option<u8>,
    pub adconvtyp: Option<u8>,
    /// AC-3 bsid 6: the 8 reserved bits of xbsi2 and the encoder info bit.
    pub xbsi2: Option<u8>,
    pub encinfo: Option<bool>,
    /// E-AC-3: whether the mixing metadata / information metadata is present.
    pub mixmdate: bool,
    pub infomdate: bool,
    pub lfemixlevcod: Option<u8>,
    pub pgmscl: Option<u8>,
    pub pgmscl2: Option<u8>,
    pub extpgmscl: Option<u8>,
    pub mixdef: Option<u8>,
    pub premixcmpsel: Option<bool>,
    pub drcsrc: Option<bool>,
    pub premixcmpscl: Option<u8>,
    /// Length in bits of the skipped mixing data (mixdef 2 and 3).
    pub mixdata_bits: Option<u32>,
    pub panmean: Option<u8>,
    pub paninfo: Option<u8>,
    pub panmean2: Option<u8>,
    pub paninfo2: Option<u8>,
    /// Per block mixing configuration (empty without frmmixcfginfo).
    pub blkmixcfginfo: Vec<Option<u8>>,
    pub adconvtyp2: Option<u8>,
    pub sourcefscod: Option<bool>,
    pub convsync: Option<bool>,
    /// E-AC-3 converted stream: the frame size code of the AC-3 frame it was converted from.
    pub frmsizecod_conv: Option<u8>,
    /// Additional bit stream information (bytes), if present.
    pub addbsi: Option<Vec<u8>>,
}

impl DolbyHeader {
    /// Whether the additional bit stream information carries the E-AC-3 JOC (Dolby Atmos) extension flag.
    pub fn joc(&self) -> bool {
        self.addbsi.as_ref().is_some_and(|a| a.len() >= 2 && a[0] & 1 == 1)
    }
}

const AC3_BITRATES: [u32; 19] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640];
const AC3_RATES: [u32; 3] = [48000, 44100, 32000];
const EAC3_BLOCKS: [u32; 4] = [1, 2, 3, 6];

/// AC-3 frame size in bytes and the bit rate (kbit/s) of a frame size code.
fn ac3_size(fscod: u8, frmsizecod: u8) -> Option<(usize, u32)> {
    if fscod > 2 || frmsizecod > 37 {
        return None;
    }
    let kbps = AC3_BITRATES[(frmsizecod >> 1) as usize];
    let words = match fscod {
        0 => kbps * 2,
        1 => kbps * 1000 * 1536 / (44100 * 16) + (frmsizecod & 1) as u32,
        _ => kbps * 3,
    };
    Some((words as usize * 2, kbps))
}

fn ac3_len(d: &[u8]) -> Option<usize> {
    if d.len() < 6 || d[0] != 0x0B || d[1] != 0x77 || d[5] >> 3 > 8 {
        return None;
    }
    ac3_size(d[4] >> 6, d[4] & 0x3F).map(|s| s.0)
}

fn eac3_len(d: &[u8]) -> Option<usize> {
    if d.len() < 6 || d[0] != 0x0B || d[1] != 0x77 || !(11..=16).contains(&(d[5] >> 3)) {
        return None;
    }
    let words = ((d[2] as usize & 7) << 8 | d[3] as usize) + 1;
    (words >= 2).then_some(words * 2)
}

/// Size in bytes of the frame that starts `d` (its header), if `d` starts with a frame header.
pub fn frame_len(codec: FrameCodec, d: &[u8]) -> Option<usize> {
    match codec {
        FrameCodec::Ac3 => ac3_len(d),
        FrameCodec::Eac3 => eac3_len(d),
        FrameCodec::Aac => parse_adts(d).map(|h| h.frame_length),
    }
}

/// Stream type of an E-AC-3 syncframe (0 independent, 1 dependent, 2 converted AC-3).
#[allow(dead_code)] // only the tests use it
pub fn eac3_strmtyp(frame: &[u8]) -> Option<u8> {
    eac3_len(frame).map(|_| frame[2] >> 6)
}

/// Parses the header of an AC-3 (bsid <= 8) or E-AC-3 (bsid 11..=16) syncframe; `d` needs to hold the whole bit
/// stream information (about 20 bytes, with the additional information as long as it is).
pub fn parse_dolby(d: &[u8]) -> Option<DolbyHeader> {
    if d.len() < 6 || d[0] != 0x0B || d[1] != 0x77 {
        return None;
    }
    match d[5] >> 3 {
        0..=8 => parse_ac3(d),
        11..=16 => parse_eac3(d),
        _ => None,
    }
}

fn read_addbsi(b: &mut Bits) -> Option<Option<Vec<u8>>> {
    if !b.flag()? {
        return Some(None);
    }
    let len = b.get(6)? as usize + 1;
    let mut v = Vec::with_capacity(len);
    for _ in 0..len {
        v.push(b.u8(8)?);
    }
    Some(Some(v))
}

fn parse_ac3(d: &[u8]) -> Option<DolbyHeader> {
    let mut b = Bits::new(d);
    b.skip(32)?; // syncword, crc1
    let fscod = b.u8(2)?;
    let frmsizecod = b.u8(6)?;
    let (frame_len, kbps) = ac3_size(fscod, frmsizecod)?;
    let bsid = b.u8(5)?;
    if bsid > 8 {
        return None;
    }
    let mut h = DolbyHeader {
        eac3: false,
        bsid,
        fscod,
        sample_rate: AC3_RATES[fscod as usize],
        frame_len,
        samples: 1536,
        frmsizecod: Some(frmsizecod),
        bitrate_kbps: Some(kbps),
        ..Default::default()
    };
    h.bsmod = Some(b.u8(3)?);
    h.acmod = b.u8(3)?;
    if h.acmod & 1 == 1 && h.acmod != 1 {
        h.cmixlev = Some(b.u8(2)?);
    }
    if h.acmod & 4 != 0 {
        h.surmixlev = Some(b.u8(2)?);
    }
    if h.acmod == 2 {
        h.dsurmod = Some(b.u8(2)?);
    }
    h.lfeon = b.flag()?;
    h.dialnorm = b.u8(5)?;
    h.compre = b.flag()?;
    if h.compre {
        h.compr = Some(b.u8(8)?);
    }
    h.langcod = b.opt(8)?;
    h.audprodie = b.flag()?;
    if h.audprodie {
        h.mixlevel = Some(b.u8(5)?);
        h.roomtyp = Some(b.u8(2)?);
    }
    if h.acmod == 0 {
        h.dialnorm2 = Some(b.u8(5)?);
        h.compr2 = b.opt(8)?;
        h.langcod2 = b.opt(8)?;
        if b.flag()? {
            h.mixlevel2 = Some(b.u8(5)?);
            h.roomtyp2 = Some(b.u8(2)?);
        }
    }
    h.copyrightb = Some(b.flag()?);
    h.origbs = Some(b.flag()?);
    if bsid == 6 {
        if b.flag()? {
            h.dmixmod = Some(b.u8(2)?);
            h.ltrtcmixlev = Some(b.u8(3)?);
            h.ltrtsurmixlev = Some(b.u8(3)?);
            h.lorocmixlev = Some(b.u8(3)?);
            h.lorosurmixlev = Some(b.u8(3)?);
        }
        if b.flag()? {
            h.dsurexmod = Some(b.u8(2)?);
            h.dheadphonmod = Some(b.u8(2)?);
            h.adconvtyp = Some(b.u8(1)?);
            h.xbsi2 = Some(b.u8(8)?);
            h.encinfo = Some(b.flag()?);
        }
    } else {
        if b.flag()? {
            h.timecod1 = Some(b.get(14)? as u16);
        }
        if b.flag()? {
            h.timecod2 = Some(b.get(14)? as u16);
        }
    }
    h.addbsi = read_addbsi(&mut b)?;
    Some(h)
}

fn parse_eac3(d: &[u8]) -> Option<DolbyHeader> {
    let mut b = Bits::new(d);
    b.skip(16)?;
    let strmtyp = b.u8(2)?;
    let substreamid = b.u8(3)?;
    let frmsiz = b.get(11)? as u16;
    let fscod = b.u8(2)?;
    let (fscod2, numblkscod, sample_rate) = if fscod == 3 {
        let f2 = b.u8(2)?;
        if f2 == 3 {
            return None;
        }
        (Some(f2), 3, [24000, 22050, 16000][f2 as usize])
    } else {
        (None, b.u8(2)?, AC3_RATES[fscod as usize])
    };
    let blocks = EAC3_BLOCKS[numblkscod as usize];
    let mut h = DolbyHeader {
        eac3: true,
        fscod,
        fscod2,
        sample_rate,
        frame_len: (frmsiz as usize + 1) * 2,
        samples: blocks * 256,
        strmtyp: Some(strmtyp),
        substreamid: Some(substreamid),
        frmsiz: Some(frmsiz),
        numblkscod: Some(numblkscod),
        ..Default::default()
    };
    h.acmod = b.u8(3)?;
    h.lfeon = b.flag()?;
    h.bsid = b.u8(5)?;
    if !(11..=16).contains(&h.bsid) {
        return None;
    }
    h.dialnorm = b.u8(5)?;
    h.compre = b.flag()?;
    if h.compre {
        h.compr = Some(b.u8(8)?);
    }
    if h.acmod == 0 {
        h.dialnorm2 = Some(b.u8(5)?);
        h.compr2 = b.opt(8)?;
    }
    if strmtyp == 1 && b.flag()? {
        h.chanmap = Some(b.get(16)? as u16);
    }
    h.mixmdate = b.flag()?;
    if h.mixmdate {
        let acmod = h.acmod;
        if acmod > 2 {
            h.dmixmod = Some(b.u8(2)?);
        }
        if acmod & 1 == 1 && acmod > 2 {
            h.ltrtcmixlev = Some(b.u8(3)?);
            h.lorocmixlev = Some(b.u8(3)?);
        }
        if acmod & 4 != 0 {
            h.ltrtsurmixlev = Some(b.u8(3)?);
            h.lorosurmixlev = Some(b.u8(3)?);
        }
        if h.lfeon {
            h.lfemixlevcod = b.opt(5)?;
        }
        if strmtyp == 0 {
            h.pgmscl = b.opt(6)?;
            if acmod == 0 {
                h.pgmscl2 = b.opt(6)?;
            }
            h.extpgmscl = b.opt(6)?;
            let mixdef = b.u8(2)?;
            h.mixdef = Some(mixdef);
            match mixdef {
                1 => {
                    h.premixcmpsel = Some(b.flag()?);
                    h.drcsrc = Some(b.flag()?);
                    h.premixcmpscl = Some(b.u8(3)?);
                }
                2 => {
                    b.skip(12)?;
                    h.mixdata_bits = Some(12);
                }
                3 => {
                    let bits = (b.get(5)? + 2) * 8;
                    b.skip(bits as usize)?;
                    h.mixdata_bits = Some(bits);
                }
                _ => {}
            }
            if acmod < 2 {
                if b.flag()? {
                    h.panmean = Some(b.u8(8)?);
                    h.paninfo = Some(b.u8(6)?);
                }
                if acmod == 0 && b.flag()? {
                    h.panmean2 = Some(b.u8(8)?);
                    h.paninfo2 = Some(b.u8(6)?);
                }
            }
            if b.flag()? {
                if numblkscod == 0 {
                    h.blkmixcfginfo.push(Some(b.u8(5)?));
                } else {
                    for _ in 0..blocks {
                        h.blkmixcfginfo.push(b.opt(5)?);
                    }
                }
            }
        }
    }
    h.infomdate = b.flag()?;
    if h.infomdate {
        h.bsmod = Some(b.u8(3)?);
        h.copyrightb = Some(b.flag()?);
        h.origbs = Some(b.flag()?);
        if h.acmod == 2 {
            h.dsurmod = Some(b.u8(2)?);
            h.dheadphonmod = Some(b.u8(2)?);
        }
        if h.acmod >= 6 {
            h.dsurexmod = Some(b.u8(2)?);
        }
        h.audprodie = b.flag()?;
        if h.audprodie {
            h.mixlevel = Some(b.u8(5)?);
            h.roomtyp = Some(b.u8(2)?);
            h.adconvtyp = Some(b.u8(1)?);
        }
        if h.acmod == 0 && b.flag()? {
            h.mixlevel2 = Some(b.u8(5)?);
            h.roomtyp2 = Some(b.u8(2)?);
            h.adconvtyp2 = Some(b.u8(1)?);
        }
        if fscod < 3 {
            h.sourcefscod = Some(b.flag()?);
        }
    }
    if strmtyp == 0 && numblkscod != 3 {
        h.convsync = Some(b.flag()?);
    }
    if strmtyp == 2 {
        // With six blocks the frame size code is always there (blkid is implied).
        let blkid = if numblkscod == 3 { true } else { b.flag()? };
        if blkid {
            h.frmsizecod_conv = Some(b.u8(6)?);
        }
    }
    h.addbsi = read_addbsi(&mut b)?;
    Some(h)
}

// ------------------------------------------------------------------------------------------------ ADTS

/// An ADTS frame header (ISO 14496-3 / 13818-7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdtsHeader {
    /// The ID bit: MPEG-2 (true) or MPEG-4 (false).
    pub mpeg2: bool,
    pub protection_absent: bool,
    /// The 2-bit profile field: audio object type - 1 (1 is AAC-LC).
    pub profile: u8,
    pub sampling_frequency_index: u8,
    /// 0 means the channels are in a program config element in the stream.
    pub channel_configuration: u8,
    /// Bytes of the whole frame including this header.
    pub frame_length: usize,
    pub buffer_fullness: u16,
    /// Number of raw data blocks in the frame (the field + 1).
    pub raw_data_blocks: u8,
}

#[allow(dead_code)] // only the tests use it
const ADTS_RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

impl AdtsHeader {
    /// Header size in bytes (with the CRC when there is one).
    pub fn header_len(&self) -> usize {
        if self.protection_absent { 7 } else { 9 }
    }

    #[allow(dead_code)] // only the tests use it
    pub fn sample_rate(&self) -> u32 {
        ADTS_RATES[self.sampling_frequency_index as usize]
    }

    /// Samples per channel in the frame.
    pub fn samples(&self) -> u32 {
        1024 * self.raw_data_blocks as u32
    }
}

pub fn parse_adts(d: &[u8]) -> Option<AdtsHeader> {
    let mut b = Bits::new(d);
    if b.get(12)? != 0xFFF {
        return None;
    }
    let mpeg2 = b.flag()?;
    if b.get(2)? != 0 {
        return None;
    }
    let protection_absent = b.flag()?;
    let profile = b.u8(2)?;
    let sampling_frequency_index = b.u8(4)?;
    if sampling_frequency_index > 12 {
        return None;
    }
    b.skip(1)?; // private
    let channel_configuration = b.u8(3)?;
    b.skip(4)?; // original, home, copyright id bit and start
    let frame_length = b.get(13)? as usize;
    let buffer_fullness = b.get(11)? as u16;
    let raw_data_blocks = b.u8(2)? + 1;
    let h = AdtsHeader { mpeg2, protection_absent, profile, sampling_frequency_index, channel_configuration, frame_length, buffer_fullness, raw_data_blocks };
    (frame_length >= h.header_len()).then_some(h)
}

// ------------------------------------------------------------------------------------------------ splitting

/// Whether a valid frame header of `codec` starts `rest`.
fn starts_frame(codec: FrameCodec, rest: &[u8]) -> bool {
    frame_len(codec, rest).is_some()
}

/// The frames of a raw stream as `(offset, length)`. After garbage it resyncs to the next position where a header
/// parses, the whole frame is there and the next frame starts right behind it (or the data ends); a frame
/// right behind a frame is taken without that check.
pub fn split_frames(codec: FrameCodec, data: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0;
    // Where the last frame ended: a header right there is trusted (we are in sync), anywhere else it needs a
    // frame behind it.
    let mut synced = usize::MAX;
    while pos < data.len() {
        let ok = frame_len(codec, &data[pos..]).filter(|&len| {
            let end = pos + len;
            end <= data.len() && (pos == synced || end == data.len() || starts_frame(codec, &data[end..]))
        });
        match ok {
            Some(len) => {
                out.push((pos, len));
                pos += len;
                synced = pos;
            }
            None => pos += 1,
        }
    }
    out
}

// ------------------------------------------------------------------------------------------------ probing

const NEEDS_TRACK: &str = "Frame-based editing needs an AC-3, E-AC-3 or AAC second track";

/// How many packets are looked at.
const PROBE_PACKETS: usize = 16;

/// The frame grid of `stream` of `file`, or why frame-based editing is not possible for it.
pub fn probe_grid(tools: &Tools, file: &Path, stream: &AudioStream) -> Result<FrameGrid, String> {
    let codec = FrameCodec::from_name(&stream.codec).ok_or(NEEDS_TRACK)?;
    let profile = stream.profile.to_ascii_lowercase();
    if codec == FrameCodec::Aac && !profile.is_empty() && profile != "lc" {
        return Err("Frame-based editing needs AAC-LC: ffmpeg can only encode AAC-LC (this is HE-AAC or another profile)".into());
    }
    if codec == FrameCodec::Eac3 && profile.contains("atmos") {
        return Err("Frame-based editing does not support E-AC-3 with Dolby Atmos".into());
    }
    if codec != FrameCodec::Aac && !DOLBY_RATES.contains(&stream.sample_rate) {
        return Err(format!("ffmpeg cannot encode {} at {} Hz (48000, 44100 or 32000 Hz only)", if codec == FrameCodec::Ac3 { "AC-3" } else { "E-AC-3" }, stream.sample_rate));
    }
    let (first_pts, start_time, dur_time, rate, skip) = probe_packets(tools, file, stream)?;
    let bytes = extract_frames(tools, file, stream, codec)?;
    let frames = split_frames(codec, &bytes);
    if frames.is_empty() {
        return Err("Cannot read the frames of the second track".into());
    }
    let mut expected = match codec {
        FrameCodec::Aac => 1024,
        _ => 1536,
    };
    for &(at, len) in &frames {
        let f = &bytes[at..at + len];
        match codec {
            FrameCodec::Ac3 => {}
            FrameCodec::Eac3 => {
                let h = parse_dolby(f).ok_or("Cannot read the E-AC-3 frame headers")?;
                if h.strmtyp != Some(0) {
                    return Err("Frame-based editing does not support E-AC-3 with dependent substreams".into());
                }
                if h.substreamid != Some(0) {
                    return Err("Frame-based editing does not support E-AC-3 with several programs".into());
                }
                if h.joc() {
                    return Err("Frame-based editing does not support E-AC-3 with Dolby Atmos".into());
                }
                if h.samples != 1536 {
                    return Err(format!("Frame-based editing needs E-AC-3 frames of 6 blocks (this has {} samples per frame)", h.samples));
                }
            }
            FrameCodec::Aac => {
                let h = parse_adts(f).ok_or("Cannot read the AAC frame headers")?;
                if h.channel_configuration == 0 {
                    return Err("Frame-based editing does not support AAC with a program config element (channel configuration 0)".into());
                }
                if h.profile != 1 {
                    return Err("Frame-based editing needs AAC-LC: ffmpeg can only encode AAC-LC".into());
                }
                expected = h.samples();
            }
        }
    }
    let samples = (dur_time * rate as f64).round() as u32;
    if samples != expected {
        return Err(format!("Unexpected frame length of {samples} samples (expected {expected})"));
    }
    // In whole samples.
    let phase_samples = match skip {
        Some(skip) => (-(skip as i64)).rem_euclid(samples as i64),
        None => (((first_pts - start_time) * rate as f64).round() as i64).rem_euclid(samples as i64),
    };
    let lead = skip.map_or(0, |s| s.div_ceil(samples as u64) as usize);
    Ok(FrameGrid { codec, rate, samples, phase: phase_samples as f64 / rate as f64, lead })
}

/// ffprobe's first packets of the stream: the time of the first one, the start time of the stream, the duration of
/// a packet, the sample rate and the samples the decoder skips at the start (if the first packet says so).
fn probe_packets(tools: &Tools, file: &Path, stream: &AudioStream) -> Result<(f64, f64, f64, u32, Option<u64>), String> {
    let out = ffmpeg::command(&tools.ffprobe)
        .args(["-v", "error", "-select_streams", &format!("a:{}", stream.audio_index), "-read_intervals", &format!("%+#{PROBE_PACKETS}")])
        .args(["-show_packets", "-show_entries", "packet=pts_time,duration_time,size:packet_side_data:stream=codec_name,profile,sample_rate,channels,start_time", "-of", "json"])
        .arg(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cannot run ffprobe: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().last().unwrap_or("ffprobe failed").to_owned());
    }
    let json: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("ffprobe output: {e}"))?;
    let num = |v: &Value| match v {
        Value::String(s) => s.parse::<f64>().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    let packets = json["packets"].as_array().ok_or("ffprobe found no packets")?;
    let first = packets.iter().find_map(|p| num(&p["pts_time"])).ok_or("The second track's packets have no times")?;
    let dur = packets.iter().find_map(|p| num(&p["duration_time"])).filter(|d| *d > 0.0).ok_or("The second track's packets have no duration")?;
    let s = &json["streams"][0];
    let start = num(&s["start_time"]).unwrap_or(0.0);
    let rate = num(&s["sample_rate"]).map(|r| r as u32).filter(|r| *r > 0).unwrap_or(stream.sample_rate);
    let skip = packets[0]["side_data_list"].as_array().into_iter().flatten().find_map(|d| d["skip_samples"].as_u64()).filter(|s| *s > 0);
    Ok((first, start, dur, rate, skip))
}

/// The first packets of the stream as a raw elementary stream (ac3, eac3 or ADTS).
fn extract_frames(tools: &Tools, file: &Path, stream: &AudioStream, codec: FrameCodec) -> Result<Vec<u8>, String> {
    let out = ffmpeg::command(&tools.ffmpeg)
        .args(["-hide_banner", "-nostdin", "-v", "error", "-i"])
        .arg(file)
        .args(["-map", &format!("0:a:{}", stream.audio_index), "-vn", "-sn", "-dn", "-c", "copy", "-frames:a", &PROBE_PACKETS.to_string(), "-f", codec.muxer(), "pipe:1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cannot run ffmpeg: {e}"))?;
    if !out.status.success() || out.stdout.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Cannot read the frames of the second track: {}", err.lines().last().unwrap_or("ffmpeg failed")));
    }
    Ok(out.stdout)
}

// ------------------------------------------------------------------------------------------------ planning

/// What an output frame is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameAction {
    /// A copy of this source frame.
    Copy(usize),
    /// Encoded from the mixed audio.
    Encode,
}

/// Offsets closer than this (seconds) are the same.
const SAME_OFFSET: f64 = 1e-9;

/// `source_frames` is the number of frames of the stream (`split_frames`); `Copy(i)` is the index of a frame of it
/// (the frame that starts at `boundary(n)` is `n + grid.lead`, and only frames from `u = 0` on are copied).
///
/// The output frames `0 .. ceil(end / d)` of `edit` (Untouched stretch, `u = t + offset`). The decoder's output for
/// frame `m` is the overlap-add of its window with the previous frame's, and frame `m`'s own window reaches
/// `ov = codec.overlap_samples()` samples past its slot, so a copy reproduces the target only if the target equals
/// that frame's source audio over its whole support `[m * d, (m + 1) * d + ov)`. A frame is therefore a copy of a
/// source frame when its support (the part beyond `end` does not count, the frame itself does) lies completely in
/// one clean range of a segment (see [`Edit::clean_ranges`]; neighbouring ranges with the same offset count as one;
/// at a hard join this makes the frame before the join the encoded one), at an aligned offset, and the source frame
/// exists. Everything else is encoded. As a safety net the [`JOIN_MARGIN`] frames before a jump between copied
/// source frames (`Copy(a)` then `Copy(b)`, `b != a + 1`) are encoded too.
pub fn plan(edit: &Edit, grid: &FrameGrid, source_frames: usize, end: f64) -> Vec<FrameAction> {
    let d = grid.duration();
    let tol = 0.25 / grid.rate as f64;
    let ov = grid.codec.overlap_samples() as f64 / grid.rate as f64;
    let count = ((end / d) - 1e-9).ceil().max(0.0) as usize;
    // Clean ranges in time order, neighbours with the same offset merged (a seamless cut).
    let mut ranges = edit.clean_ranges();
    ranges.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64, usize)> = Vec::new();
    for r in ranges {
        match merged.last_mut() {
            Some(last) if (last.1 - r.0).abs() <= SAME_OFFSET && (edit.offsets[last.2] - edit.offsets[r.2]).abs() <= SAME_OFFSET => last.1 = r.1,
            _ => merged.push(r),
        }
    }
    let mut actions: Vec<FrameAction> = (0..count)
        .map(|m| {
            let (lo, hi) = (m as f64 * d, (m + 1) as f64 * d);
            let hi = (hi + ov).min(end.max(hi));
            // Ranges are disjoint: the last one that starts at or before the frame is the only candidate.
            let i = merged.partition_point(|r| r.0 <= lo + tol);
            let Some(&(a, b, k)) = i.checked_sub(1).map(|i| &merged[i]) else { return FrameAction::Encode };
            if a > lo + tol || b < hi - tol {
                return FrameAction::Encode;
            }
            let u = lo + edit.offsets[k];
            let n = ((u - grid.phase) / d).round();
            if n < 0.0 || n + grid.lead as f64 >= source_frames as f64 || (u - grid.boundary(n as i64)).abs() > 0.5 / grid.rate as f64 {
                return FrameAction::Encode;
            }
            FrameAction::Copy(n as usize + grid.lead)
        })
        .collect();
    // Re-encode the frames before a jump between copied source frames.
    let original = actions.clone();
    for m in 1..count {
        if let (FrameAction::Copy(a), FrameAction::Copy(b)) = (original[m - 1], original[m])
            && b != a + 1
        {
            for x in &mut actions[m.saturating_sub(JOIN_MARGIN)..m] {
                *x = FrameAction::Encode;
            }
        }
    }
    actions
}

/// The maximal runs of encoded frames as `[start, end)`.
pub fn plan_spans(actions: &[FrameAction]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, a) in actions.iter().enumerate() {
        match (a, start) {
            (FrameAction::Encode, None) => start = Some(i),
            (FrameAction::Copy(_), Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, actions.len()));
    }
    out
}

#[cfg(test)]
#[allow(clippy::needless_range_loop)]
mod tests {
    use super::*;
    use crate::cut::{GapFill, GapMode};

    fn grid() -> FrameGrid {
        FrameGrid { codec: FrameCodec::Ac3, rate: 48000, samples: 1536, phase: 0.0, lead: 0 }
    }

    fn two(cuts: f64, offsets: [f64; 2], fill: GapFill) -> Edit {
        Edit { cuts: vec![cuts], resume: vec![cuts], head: None, tail: None, offsets: offsets.to_vec(), gaps: vec![fill], original_fx: Default::default(), pitch_cents: 0.0 }
    }

    fn copies(a: &[FrameAction]) -> Vec<Option<usize>> {
        a.iter().map(|x| if let FrameAction::Copy(n) = x { Some(*n) } else { None }).collect()
    }

    // ---- grid

    #[test]
    fn grid_arithmetic() {
        let g = FrameGrid { phase: 0.027, ..grid() };
        assert!((g.duration() - 0.032).abs() < 1e-12);
        assert_eq!(g.frame_at_u(0.027), 0);
        assert_eq!(g.frame_at_u(0.026), -1);
        assert_eq!(g.frame_at_u(0.027 + 0.032 * 5.0), 5);
        assert!((g.boundary(3) - (0.027 + 0.096)).abs() < 1e-12);
        assert!((g.snap_u(0.040) - 0.027).abs() < 1e-12);
        assert!((g.snap_u(0.050) - 0.059).abs() < 1e-12);
        assert!((g.snap_offset(-0.005) - (-0.005)).abs() < 1e-12);
        assert!(g.aligned_offset(0.027 - 0.064));
        assert!(g.aligned_offset(0.027 - 0.064 + 0.4 / 48000.0));
        assert!(!g.aligned_offset(0.027 - 0.064 + 0.6 / 48000.0));
        assert!(!g.aligned_offset(0.0));
    }

    // ---- headers (the first bytes of frames made with ffmpeg)

    const AC3_STEREO: [u8; 32] = [
        0x0b, 0x77, 0xfe, 0x95, 0x14, 0x40, 0x43, 0xe1, 0x06, 0xf4, 0x63, 0x70, 0xc0, 0xc0, 0xc2, 0x18, 0x18, 0x18, 0x7f, 0xf7,
        0xae, 0xfd, 0xf3, 0xe7, 0xcf, 0x9f, 0x38, 0xef, 0x70, 0xdf, 0xbe, 0x86,
    ];

    #[test]
    fn ac3_stereo_192k() {
        let h = parse_dolby(&AC3_STEREO).unwrap();
        assert!(!h.eac3);
        assert_eq!((h.bsid, h.fscod, h.sample_rate, h.samples), (8, 0, 48000, 1536));
        assert_eq!((h.frmsizecod, h.bitrate_kbps, h.frame_len), (Some(20), Some(192), 768));
        assert_eq!(frame_len(FrameCodec::Ac3, &AC3_STEREO), Some(768));
        assert_eq!((h.bsmod, h.acmod, h.lfeon, h.dsurmod, h.dialnorm), (Some(0), 2, false, Some(0), 31));
        assert!(!h.compre && !h.audprodie && h.addbsi.is_none());
        assert_eq!((h.cmixlev, h.surmixlev, h.dmixmod), (None, None, None));
    }

    #[test]
    fn ac3_sizes_follow_the_table() {
        // 44.1 kHz, 64 kbit/s: 139 words for an even code, 140 for an odd one; 32 kHz 192 kbit/s: 576 words.
        assert_eq!(ac3_size(1, 8), Some((278, 64)));
        assert_eq!(ac3_size(1, 9), Some((280, 64)));
        assert_eq!(ac3_size(2, 20), Some((1152, 192)));
        assert_eq!(ac3_size(0, 36), Some((2560, 640)));
        assert_eq!(ac3_size(0, 38), None);
        assert_eq!(ac3_size(3, 0), None);
    }

    /// Options: -dialnorm -27 -dsur_mode on -room_type large -mixing_level 100 (stereo, bsid 6 is not forced).
    const AC3_DSUR: [u8; 32] = [
        0x0b, 0x77, 0x20, 0xbe, 0x14, 0x40, 0x53, 0x06, 0x8a, 0x0d, 0xe8, 0xc6, 0xe1, 0x81, 0x81, 0x84, 0x30, 0x30, 0x30, 0xff,
        0xef, 0x5d, 0xfb, 0xe7, 0xcf, 0x9f, 0x3e, 0x71, 0xde, 0xe1, 0xbf, 0x7d,
    ];

    #[test]
    fn ac3_stereo_with_surround_flag_and_production_info() {
        let h = parse_dolby(&AC3_DSUR).unwrap();
        assert_eq!((h.bsid, h.acmod, h.dsurmod, h.dialnorm), (8, 2, Some(2), 24));
        assert!(h.audprodie);
        assert_eq!((h.mixlevel, h.roomtyp), (Some(20), Some(1)));
        assert_eq!((h.copyrightb, h.origbs), (Some(false), Some(true)));
    }

    /// 5.1, 448 kbit/s, with every option that needs the alternate bit stream syntax.
    const AC3_51_XBSI: [u8; 32] = [
        0x0b, 0x77, 0x9f, 0x7e, 0x1e, 0x30, 0xe3, 0xd9, 0xcd, 0x6d, 0xa6, 0xd4, 0x00, 0x07, 0xdf, 0xf3, 0x3f, 0xe1, 0x08, 0x3f,
        0x87, 0xf0, 0xfe, 0x1b, 0xab, 0x87, 0xd0, 0xdf, 0x7f, 0xce, 0xaf, 0x9f,
    ];

    #[test]
    fn ac3_51_with_xbsi() {
        let h = parse_dolby(&AC3_51_XBSI).unwrap();
        assert_eq!((h.bsid, h.fscod, h.frmsizecod, h.bitrate_kbps, h.frame_len), (6, 0, Some(30), Some(448), 1792));
        assert_eq!((h.acmod, h.lfeon, h.dialnorm), (7, true, 27));
        // center_mixlev 0.707 -> 0 (-3 dB), surround_mixlev 0.5 -> 1 (-6 dB).
        assert_eq!((h.cmixlev, h.surmixlev, h.dsurmod), (Some(0), Some(1), None));
        assert!(h.audprodie);
        assert_eq!((h.mixlevel, h.roomtyp), (Some(25), Some(2)));
        assert_eq!((h.copyrightb, h.origbs), (Some(true), Some(false)));
        assert_eq!((h.dmixmod, h.ltrtcmixlev, h.ltrtsurmixlev, h.lorocmixlev, h.lorosurmixlev), (Some(2), Some(6), Some(6), Some(4), Some(6)));
        assert_eq!((h.dsurexmod, h.dheadphonmod, h.adconvtyp), (Some(2), Some(2), Some(1)));
        assert_eq!((h.timecod1, h.timecod2, h.addbsi.clone()), (None, None, None));
    }

    const EAC3_51: [u8; 32] = [
        0x0b, 0x77, 0x04, 0xff, 0x3f, 0x86, 0xc0, 0x00, 0x00, 0x04, 0x00, 0x00, 0x40, 0x08, 0x00, 0x00, 0x88, 0x06, 0x18, 0x61,
        0x86, 0x1f, 0xf3, 0xab, 0xe7, 0xcf, 0x9f, 0x3e, 0x7c, 0xf9, 0xf3, 0xe7,
    ];

    #[test]
    fn eac3_51() {
        let h = parse_dolby(&EAC3_51).unwrap();
        assert!(h.eac3);
        assert_eq!((h.strmtyp, h.substreamid, h.frmsiz, h.fscod, h.numblkscod), (Some(0), Some(0), Some(1279), 0, Some(3)));
        assert_eq!((h.frame_len, h.samples, h.sample_rate, h.bsid), (2560, 1536, 48000, 16));
        assert_eq!(frame_len(FrameCodec::Eac3, &EAC3_51), Some(2560));
        assert_eq!((h.acmod, h.lfeon, h.dialnorm, h.compre), (7, true, 27, false));
        assert!(h.addbsi.is_none() && !h.joc());
    }

    const EAC3_51_MIX: [u8; 32] = [
        0x0b, 0x77, 0x04, 0xff, 0x3f, 0x87, 0xdb, 0x4d, 0x80, 0x8c, 0xe6, 0x00, 0x00, 0x00, 0x20, 0x00, 0x02, 0x00, 0x40, 0x00,
        0x04, 0x40, 0x30, 0xc3, 0x0c, 0x30, 0xff, 0x9d, 0x5f, 0x3e, 0x7c, 0xf9,
    ];

    #[test]
    fn eac3_51_with_mixing_metadata() {
        let h = parse_dolby(&EAC3_51_MIX).unwrap();
        assert_eq!((h.acmod, h.dialnorm, h.bsid), (7, 31, 16));
        assert!(h.mixmdate && h.infomdate);
        assert_eq!((h.dmixmod, h.ltrtcmixlev, h.ltrtsurmixlev, h.lorocmixlev, h.lorosurmixlev), (Some(2), Some(6), Some(6), Some(4), Some(6)));
        assert_eq!((h.copyrightb, h.roomtyp, h.mixlevel), (Some(true), Some(2), Some(25)));
    }

    const ADTS_STEREO: [u8; 32] = [
        0xff, 0xf1, 0x4c, 0x80, 0x18, 0x3f, 0xfc, 0xde, 0x02, 0x00, 0x4c, 0x61, 0x76, 0x63, 0x36, 0x33, 0x2e, 0x32, 0x34, 0x2e,
        0x31, 0x30, 0x30, 0x00, 0x42, 0x58, 0x9f, 0xff, 0xff, 0xff, 0xc0, 0x00,
    ];

    #[test]
    fn adts_stereo() {
        let h = parse_adts(&ADTS_STEREO).unwrap();
        assert_eq!((h.mpeg2, h.protection_absent, h.profile, h.sampling_frequency_index, h.channel_configuration), (false, true, 1, 3, 2));
        assert_eq!((h.frame_length, h.raw_data_blocks, h.buffer_fullness), (193, 1, 0x7ff));
        assert_eq!((h.sample_rate(), h.samples(), h.header_len()), (48000, 1024, 7));
        assert_eq!(frame_len(FrameCodec::Aac, &ADTS_STEREO), Some(193));
        assert!(parse_adts(&ADTS_STEREO[1..]).is_none());
        assert!(parse_adts(&[0xff, 0xf1]).is_none());
    }

    /// A stream of `n` frames of `header` padded with zeros to `len` bytes.
    fn synth(header: &[u8], len: usize, n: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..n {
            out.extend_from_slice(header);
            out.resize(out.len() + len - header.len(), 0);
        }
        out
    }

    #[test]
    fn splitting_resyncs_after_garbage() {
        for (codec, header, len) in [(FrameCodec::Ac3, &AC3_STEREO[..], 768), (FrameCodec::Eac3, &EAC3_51[..], 2560), (FrameCodec::Aac, &ADTS_STEREO[..], 193)] {
            let clean = synth(header, len, 4);
            assert_eq!(split_frames(codec, &clean), (0..4).map(|i| (i * len, len)).collect::<Vec<_>>(), "{codec:?}");
            // Garbage in front, in the middle and a cut-off last frame.
            let mut dirty = vec![1, 2, 3, 0x0b, 0x77, 9];
            dirty.extend_from_slice(&clean[..2 * len]);
            dirty.extend_from_slice(&[0xff, 0x0b, 0x77, 0xfe]);
            dirty.extend_from_slice(&clean[2 * len..]);
            dirty.extend_from_slice(&clean[..len / 2]);
            let got = split_frames(codec, &dirty);
            assert_eq!(got, vec![(6, len), (6 + len, len), (6 + 2 * len + 4, len), (6 + 3 * len + 4, len)], "{codec:?}");
        }
        assert!(split_frames(FrameCodec::Ac3, &[]).is_empty());
        assert!(split_frames(FrameCodec::Ac3, &[0x0b, 0x77]).is_empty());
    }

    #[test]
    fn dependent_frames_are_reported() {
        // An independent frame followed by a dependent one (strmtyp 1).
        let mut dep = EAC3_51[..].to_vec();
        dep[2] = (dep[2] & 0x3f) | (1 << 6);
        let mut data = synth(&EAC3_51, 2560, 1);
        data.extend(synth(&dep, 2560, 1));
        let frames = split_frames(FrameCodec::Eac3, &data);
        assert_eq!(frames.len(), 2);
        let types: Vec<_> = frames.iter().map(|&(a, l)| eac3_strmtyp(&data[a..a + l])).collect();
        assert_eq!(types, vec![Some(0), Some(1)]);
    }

    // ---- planner

    #[test]
    fn aligned_single_segment_is_all_copies() {
        let g = grid();
        // Segment starts at t = 0.064 (two frames of silence before it): offset -0.064.
        let e = Edit::new(-0.064);
        let p = plan(&e, &g, 100, 0.032 * 10.0);
        assert_eq!(p.len(), 10);
        assert_eq!(copies(&p), vec![None, None, Some(0), Some(1), Some(2), Some(3), Some(4), Some(5), Some(6), Some(7)]);
        assert_eq!(plan_spans(&p), vec![(0, 2)]);
        // Negative delay: the first frames of the source are cut off.
        let e = Edit::new(0.064);
        let p = plan(&e, &g, 100, 0.032 * 5.0);
        assert_eq!(copies(&p), vec![Some(2), Some(3), Some(4), Some(5), Some(6)]);
        assert!(plan_spans(&p).is_empty());
        // The end of the source: later frames are encoded (silence).
        let p = plan(&Edit::new(0.0), &g, 4, 0.032 * 6.0 - 0.001);
        assert_eq!(copies(&p), vec![Some(0), Some(1), Some(2), Some(3), None, None]);
        assert_eq!(plan_spans(&p), vec![(4, 6)]);
        // A grid with a phase.
        let g = FrameGrid { phase: 0.027, ..grid() };
        let p = plan(&Edit::new(0.027 + 0.032), &g, 100, 0.032 * 3.0);
        assert_eq!(copies(&p), vec![Some(1), Some(2), Some(3)]);
        assert_eq!(plan(&Edit::new(0.0), &g, 100, 0.032 * 3.0), vec![FrameAction::Encode; 3]);
        // One frame of the stream starts before u = 0 (skipped by the decoder): indices count it; it is never copied.
        let g = FrameGrid { phase: 0.027, lead: 1, ..grid() };
        let p = plan(&Edit::new(0.027 - 0.032), &g, 4, 0.032 * 4.0);
        assert_eq!(copies(&p), vec![None, Some(1), Some(2), Some(3)]);
        let p = plan(&Edit::new(0.027), &g, 4, 0.032 * 4.0);
        assert_eq!(copies(&p), vec![Some(1), Some(2), Some(3), None]);
    }

    #[test]
    fn misaligned_offset_is_all_encoded() {
        let g = grid();
        let p = plan(&Edit::new(0.010), &g, 100, 0.032 * 8.0);
        assert_eq!(p, vec![FrameAction::Encode; 8]);
        assert_eq!(plan_spans(&p), vec![(0, 8)]);
        // Half a sample is still aligned, a whole sample is not.
        assert_eq!(plan(&Edit::new(0.4 / 48000.0), &g, 100, 0.032 * 2.0), vec![FrameAction::Copy(0), FrameAction::Copy(1)]);
        assert_eq!(plan(&Edit::new(1.0 / 48000.0), &g, 100, 0.032 * 2.0), vec![FrameAction::Encode; 2]);
    }

    #[test]
    fn seamless_cut_is_all_copies() {
        let g = grid();
        let e = two(0.96 + 0.010, [0.064, 0.064], GapFill::default());
        assert_eq!(e.join(0).kind, crate::cut::JoinKind::Seamless);
        let p = plan(&e, &g, 1000, 0.032 * 60.0);
        assert_eq!(copies(&p), (0..60).map(|m| Some(m + 2)).collect::<Vec<_>>());
    }

    #[test]
    fn a_gap_is_encoded_with_its_fades() {
        let g = grid();
        // A ends at u = 1.0 (t = 1.0), B (offset -0.192) starts at t = 1.192; silence with 10 ms fades.
        let e = two(1.0, [0.0, -0.192], GapFill { mode: GapMode::Silence, fade: 0.010, ..GapFill::default() });
        assert_eq!(e.join(0).kind, crate::cut::JoinKind::Gap);
        let p = plan(&e, &g, 1000, 0.032 * 50.0);
        // A's frames end before 0.990: frames 0..=29 are copies, 30 (0.960 .. 0.992) is not.
        // B is clean from 1.202: frame 38 starts at 1.216 (frame 37 at 1.184 is not).
        for m in 0..30 {
            assert_eq!(p[m], FrameAction::Copy(m), "{m}");
        }
        for m in 30..38 {
            assert_eq!(p[m], FrameAction::Encode, "{m}");
        }
        // B's frames are copies (frame 38 reads source frame 32), but the join margin does not apply: the frame
        // before is encoded, not a copy.
        for m in 38..50 {
            assert_eq!(p[m], FrameAction::Copy(m - 6), "{m}");
        }
        assert_eq!(plan_spans(&p), vec![(30, 38)]);
        // An original fill (crossfades of 0.2 s) and a repeat are encoded too.
        for mode in [GapMode::Original, GapMode::Repeat] {
            let e = two(1.0, [0.0, -0.192], GapFill { mode, crossfade: 0.2, repeat_crossfade: 0.05, ..GapFill::default() });
            let spans = plan_spans(&plan(&e, &g, 1000, 0.032 * 50.0));
            assert_eq!(spans.len(), 1, "{mode:?}");
            assert!(spans[0].0 <= 30 && spans[0].1 >= 38, "{mode:?} {spans:?}");
        }
    }

    #[test]
    fn an_overlap_is_encoded_over_the_crossfade() {
        let g = grid();
        // B starts at t = 0.808 (offset +0.192), A ends at t = 1.0: crossfade 0.808 .. 1.0.
        let e = two(1.0, [0.0, 0.192], GapFill::default());
        assert_eq!(e.join(0).kind, crate::cut::JoinKind::Overlap);
        let p = plan(&e, &g, 1000, 0.032 * 40.0);
        for m in 0..25 {
            assert_eq!(p[m], FrameAction::Copy(m), "{m}");
        }
        for m in 25..32 {
            assert_eq!(p[m], FrameAction::Encode, "{m}");
        }
        for m in 32..40 {
            assert_eq!(p[m], FrameAction::Copy(m + 6), "{m}");
        }
        assert_eq!(plan_spans(&p), vec![(25, 32)]);
    }

    #[test]
    fn a_hard_cut_re_encodes_the_frame_before_the_join() {
        let g = grid();
        // Three segments cut at 0.96 and 1.92 (frames 30 and 60); the middle one is deleted with ripple.
        let mut e = Edit { cuts: vec![0.96, 1.92], resume: vec![0.96, 1.92], head: None, tail: None, offsets: vec![0.0; 3], gaps: vec![GapFill::default(); 2], original_fx: Default::default(), pitch_cents: 0.0 };
        e.delete_segment(1, true, f64::INFINITY).unwrap();
        assert_eq!(e.join(0).kind, crate::cut::JoinKind::Joined);
        let p = plan(&e, &g, 1000, 0.032 * 40.0);
        for m in 0..29 {
            assert_eq!(p[m], FrameAction::Copy(m), "{m}");
        }
        assert_eq!(p[29], FrameAction::Encode, "the frame before the join reaches into the next segment");
        for m in 30..40 {
            assert_eq!(p[m], FrameAction::Copy(m + 30), "{m}");
        }
        assert_eq!(plan_spans(&p), vec![(29, 30)]);
        // The same cut in the middle of a frame (offsets not aligned across the join): the frame it is in is encoded.
        let mut e = e.clone();
        e.cuts[0] = 0.96 + 0.010;
        e.resume[0] = 1.92 + 0.010;
        let p = plan(&e, &g, 1000, 0.032 * 40.0);
        // Frame 29 ends at 0.96 and its window reaches 5.3 ms further, still before the join at 0.97.
        assert_eq!(p[29], FrameAction::Copy(29));
        assert_eq!(p[30], FrameAction::Encode);
        assert_eq!(p[31], FrameAction::Copy(61));
    }

    #[test]
    fn aac_frames_need_a_whole_frame_more_room() {
        let g = FrameGrid { codec: FrameCodec::Aac, samples: 1024, ..grid() };
        let d = g.duration();
        // Hard join at frame 30 (cuts at 30 and 60 frames, the middle segment deleted with ripple).
        let (c0, c1) = (30.0 * d, 60.0 * d);
        let mut e = Edit { cuts: vec![c0, c1], resume: vec![c0, c1], head: None, tail: None, offsets: vec![0.0; 3], gaps: vec![GapFill::default(); 2], original_fx: Default::default(), pitch_cents: 0.0 };
        e.delete_segment(1, true, f64::INFINITY).unwrap();
        let p = plan(&e, &g, 1000, d * 40.0);
        for m in 0..29 {
            assert_eq!(p[m], FrameAction::Copy(m), "{m}");
        }
        // Frame 29's window reaches a whole frame into the next segment.
        assert_eq!(p[29], FrameAction::Encode);
        assert_eq!(p[30], FrameAction::Copy(60));
        // A gap: A is clean until 0.99, so frame m needs (m + 2) * d <= 0.99 (AC-3 needs (m + 1) * d + 5.3 ms).
        let e = two(1.0, [0.0, -30.0 * d], GapFill { fade: 0.010, ..GapFill::default() });
        let p = plan(&e, &g, 1000, d * 90.0);
        assert_eq!(p[44], FrameAction::Copy(44));
        assert_eq!(p[45], FrameAction::Encode);
        assert_eq!(p[77], FrameAction::Encode);
        assert_eq!(p[78], FrameAction::Copy(48));
    }

    #[test]
    fn head_and_tail_fades_are_encoded() {
        let g = grid();
        let mut e = two(0.96, [0.0, 0.0], GapFill::default());
        e.delete_segment(0, false, f64::INFINITY).unwrap();
        // Silent until the head at 0.96, fades in over 5 ms.
        let p = plan(&e, &g, 1000, 0.032 * 34.0);
        for m in 0..31 {
            assert_eq!(p[m], FrameAction::Encode, "{m}");
        }
        assert_eq!(p[31], FrameAction::Copy(31));
        assert_eq!(p[33], FrameAction::Copy(33));
    }

    #[test]
    fn clean_ranges_of_a_plain_edit() {
        assert_eq!(Edit::new(0.5).clean_ranges(), vec![(f64::NEG_INFINITY, f64::INFINITY, 0)]);
        let e = two(1.0, [0.0, -0.192], GapFill { fade: 0.010, ..GapFill::default() });
        let r = e.clean_ranges();
        assert_eq!(r.len(), 2);
        assert!((r[0].1 - 0.990).abs() < 1e-9 && (r[1].0 - 1.202).abs() < 1e-9, "{r:?}");
    }

    // ---- the phase, with real files (needs ffmpeg and ffprobe: cargo test -- --ignored)

    use std::process::Command;

    fn tools() -> Tools {
        Tools { ffmpeg: "ffmpeg".into(), ffprobe: "ffprobe".into(), sox: None }
    }

    fn run(args: &[&str]) {
        let out = Command::new("ffmpeg").args(["-v", "error", "-y", "-nostdin"]).args(args).output().expect("ffmpeg");
        assert!(out.status.success(), "ffmpeg {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// Mono noise or 5.1 (six noises) as input arguments and the filter to use.
    fn noise_args(channels: u32) -> Vec<String> {
        let mut a = Vec::new();
        for i in 0..channels {
            a.extend(["-f".to_owned(), "lavfi".into(), "-i".into(), format!("anoisesrc=d=4:r=48000:a=0.3:seed={}", i + 1)]);
        }
        if channels == 6 {
            let ins: String = (0..6).map(|i| format!("[{i}:a]")).collect();
            a.extend(["-filter_complex".to_owned(), format!("{ins}join=inputs=6:channel_layout=5.1")]);
        }
        a
    }

    /// The samples (mono, f32) the app decodes from `file`.
    fn decode(file: &Path) -> Vec<f32> {
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-drc_scale", "0", "-i"])
            .arg(file)
            .args(["-map", "0:a:0", "-ar", "48000", "-ac", "1", "-f", "f32le", "pipe:1"])
            .output()
            .expect("ffmpeg");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
    }

    /// The shift in samples at which `part` matches `full` (the one with the smallest error near `around`).
    fn find_shift(full: &[f32], part: &[f32], around: i64) -> (i64, f64) {
        let (from, len) = (4096usize, 4000usize);
        let mut best = (0i64, f64::MAX);
        for s in around - 3000..around + 3000 {
            let mut err = 0f64;
            for i in from..from + len {
                let j = i as i64 + s;
                let a = full.get(j as usize).copied().unwrap_or(0.0);
                err += ((a - part[i]) as f64).abs();
                if err >= best.1 {
                    break;
                }
            }
            if err < best.1 {
                best = (s, err);
            }
        }
        // The decoders add dither (noise filling) that is not the same after a restart: the error is relative to
        // the level, and a wrong shift gives about 1.4 (two uncorrelated signals).
        let level = part[from..from + len].iter().map(|v| v.abs() as f64).sum::<f64>();
        (best.0, best.1 / level.max(1e-9))
    }

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn the_phase_matches_the_decoded_samples() {
        let dir = std::env::temp_dir().join("hdsync-frames-phase-test");
        std::fs::create_dir_all(&dir).unwrap();
        let tools = tools();
        let cases: &[(&str, u32, &[&str])] = &[
            ("mono.ac3", 1, &["-c:a", "ac3", "-b:a", "128k"]),
            ("51.ac3", 6, &["-c:a", "ac3", "-b:a", "448k"]),
            ("mono.eac3", 1, &["-c:a", "eac3", "-b:a", "128k"]),
            ("51.eac3", 6, &["-c:a", "eac3", "-b:a", "640k"]),
            ("mono.mka", 1, &["-c:a", "ac3", "-b:a", "128k"]),
            ("51.mka", 6, &["-c:a", "ac3", "-b:a", "448k"]),
            ("mono-eac3.mka", 1, &["-c:a", "eac3", "-b:a", "128k"]),
            ("mono.m4a", 1, &["-c:a", "aac", "-b:a", "96k"]),
            ("51.m4a", 6, &["-c:a", "aac", "-b:a", "384k"]),
            ("mono.aac", 1, &["-c:a", "aac", "-b:a", "96k"]),
            ("51.aac", 6, &["-c:a", "aac", "-b:a", "384k"]),
        ];
        let mut report = Vec::new();
        for &(name, channels, enc) in cases {
            let file = dir.join(name);
            let mut args = noise_args(channels);
            args.extend(enc.iter().map(|s| s.to_string()));
            args.push(file.to_str().unwrap().to_owned());
            run(&args.iter().map(String::as_str).collect::<Vec<_>>());
            let streams = ffmpeg::probe(&tools, &file).unwrap();
            let grid = probe_grid(&tools, &file, &streams[0]).unwrap_or_else(|e| panic!("{name}: {e}"));
            // The elementary stream, and the same without its first frames.
            let es = dir.join(format!("{name}.es.{}", grid.codec.extension()));
            run(&["-i", file.to_str().unwrap(), "-map", "0:a:0", "-c", "copy", "-f", grid.codec.muxer(), es.to_str().unwrap()]);
            let bytes = std::fs::read(&es).unwrap();
            let frames = split_frames(grid.codec, &bytes);
            assert!(frames.len() > 30, "{name}: {} frames", frames.len());
            let mut seen = Vec::new();
            for n in [3usize, 7, 20] {
                let cut = dir.join(format!("{name}.cut.{}", grid.codec.extension()));
                std::fs::write(&cut, &bytes[frames[n].0..]).unwrap();
                let full = decode(&file);
                let part = decode(&cut);
                let want = (grid.boundary(n as i64 - grid.lead as i64) * 48000.0).round() as i64;
                let (shift, err) = find_shift(&full, &part, want);
                assert!((shift - want).abs() <= 1, "{name}: frame {n}: decoded part matches at {shift}, the grid says {want} (phase {}, error {err})", grid.phase);
                assert!(err < 0.35, "{name}: frame {n}: relative error {err} at {shift}");
                seen.push(shift);
            }
            report.push(format!("{name}: phase {:.6} s ({} samples), lead {}, frame {} samples, shifts {seen:?}", grid.phase, (grid.phase * 48000.0).round(), grid.lead, grid.samples));
        }
        println!("{}", report.join("\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn the_overlap_of_a_splice_is_what_overlap_samples_says() {
        let dir = std::env::temp_dir().join("hdsync-frames-overlap-test");
        std::fs::create_dir_all(&dir).unwrap();
        let cases: &[(&str, FrameCodec, &[&str])] = &[
            ("o.ac3", FrameCodec::Ac3, &["-c:a", "ac3", "-b:a", "640k"]),
            ("o.eac3", FrameCodec::Eac3, &["-c:a", "eac3", "-b:a", "1024k"]),
            ("o.aac", FrameCodec::Aac, &["-c:a", "aac", "-b:a", "256k"]),
        ];
        for &(name, codec, enc) in cases {
            let file = dir.join(name);
            let mut args = vec!["-f", "lavfi", "-i", "anoisesrc=d=4:c=white:r=48000:a=0.3:seed=5"];
            args.extend_from_slice(enc);
            args.push(file.to_str().unwrap());
            run(&args);
            let bytes = std::fs::read(&file).unwrap();
            let frames = split_frames(codec, &bytes);
            let d = codec.overlap_samples() as usize;
            let samples = match codec { FrameCodec::Aac => 1024, _ => 1536 };
            let (n, k) = (20usize, 60usize);
            let mut spliced = bytes[..frames[n].0].to_vec();
            spliced.extend_from_slice(&bytes[frames[k].0..]);
            let sp = dir.join(format!("spliced.{}", codec.extension()));
            std::fs::write(&sp, &spliced).unwrap();
            let (full, got) = (decode(&file), decode(&sp));
            let rms = (full.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / full.len() as f64).sqrt();
            let thresh = rms * 1e-3;
            // Spliced sample n*samples + i is compared with the full decode at k*samples + i.
            let at = (n * samples) as i64;
            let diff = |i: i64| (got[(at + i) as usize] - full[((k * samples) as i64 + i) as usize]).abs() as f64;
            let before: f64 = (0..at).map(|i| (got[i as usize] - full[i as usize]).abs() as f64).fold(0.0, f64::max);
            let range = 0..(3 * samples as i64);
            let bad: Vec<i64> = range.filter(|&i| diff(i) > thresh).collect();
            let (first, last) = (bad.first().copied().unwrap_or(-1), bad.last().copied().unwrap_or(-1));
            println!("{name}: error above -60 dB in [{first}, {last}] after the splice ({} samples), max before it {before:.2e}, rms {rms:.3}", bad.len());
            assert!(before < thresh, "{name}: the audio before the splice changed");
            assert!(first >= 0 && last < d as i64, "{name}: the error is not in [0, {d})");
            assert!(last >= d as i64 - 64, "{name}: the error ends well before {d}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn probing_refuses_what_it_cannot_do() {
        let dir = std::env::temp_dir().join("hdsync-frames-refuse-test");
        std::fs::create_dir_all(&dir).unwrap();
        let tools = tools();
        let flac = dir.join("a.flac");
        run(&["-f", "lavfi", "-i", "sine=d=1", "-c:a", "flac", flac.to_str().unwrap()]);
        let s = ffmpeg::probe(&tools, &flac).unwrap();
        assert!(probe_grid(&tools, &flac, &s[0]).unwrap_err().starts_with("Frame-based editing needs an AC-3"));
        // AC-3 at 44.1 kHz works; at 24 kHz ffmpeg's encoder does not exist (nothing to test), E-AC-3 with 6 blocks is fine.
        let ac3 = dir.join("a.ac3");
        run(&["-f", "lavfi", "-i", "sine=d=1:r=44100", "-c:a", "ac3", ac3.to_str().unwrap()]);
        let s = ffmpeg::probe(&tools, &ac3).unwrap();
        let g = probe_grid(&tools, &ac3, &s[0]).unwrap();
        assert_eq!((g.rate, g.samples), (44100, 1536));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
