//! Finishing a YouTube download without ffmpeg: WebM/Opus is repacked into an Ogg Opus file
//! (same audio bits, no re-encoding) and the cover plus artist / title / album / year tags are
//! written with `lofty`.

use lofty::config::WriteOptions;
use lofty::file::TaggedFileExt;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Accessor, ItemKey, Tag, TagExt};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// Tags for a saved track. Empty fields are skipped.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SavedTags {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub year: Option<u32>,
}

// ---------------------------------------------------------------------------------------------
// WebM (Matroska) Opus → Ogg Opus

/// Repacks the Opus track of a WebM file into `dst` (RFC 7845 Ogg Opus) without decoding.
pub fn webm_opus_to_ogg(src: &Path, dst: &Path) -> Result<(), String> {
    let file = File::open(src).map_err(|e| e.to_string())?;
    let mut hint = Hint::new();
    hint.with_extension("webm");
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            MediaSourceStream::new(Box::new(file), Default::default()),
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| format!("не читается WebM: {e}"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("в файле нет звука")?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("нет параметров звука")?;
    let head = match params.extra_data.as_deref() {
        Some(head) if head.starts_with(b"OpusHead") => head.to_vec(),
        _ => opus_head(
            params.channels.as_ref().map_or(2, |c| c.count() as u8),
            312,
            params.sample_rate.unwrap_or(48_000),
        ),
    };

    let mut ogg = OggWriter::new(BufWriter::new(
        File::create(dst).map_err(|e| e.to_string())?,
    ));
    ogg.page(&[&head], 0, PAGE_BOS).map_err(|e| e.to_string())?;
    ogg.page(&[&opus_tags()], 0, 0).map_err(|e| e.to_string())?;

    let mut granule: u64 = 0;
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let mut segments = 0usize;
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(symphonia::core::errors::Error::IoError(e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(e) => return Err(format!("ошибка чтения WebM: {e}")),
        };
        if packet.track_id != track_id || packet.data.is_empty() {
            continue;
        }
        let lacing = packet.data.len() / 255 + 1;
        if segments + lacing > 255 || pending.len() >= 50 {
            let refs: Vec<&[u8]> = pending.iter().map(Vec::as_slice).collect();
            ogg.page(&refs, granule, 0).map_err(|e| e.to_string())?;
            pending.clear();
            segments = 0;
        }
        granule += opus_packet_samples(&packet.data);
        segments += lacing;
        pending.push(packet.data.into_vec());
    }
    let refs: Vec<&[u8]> = pending.iter().map(Vec::as_slice).collect();
    ogg.page(&refs, granule, PAGE_EOS)
        .and_then(|_| ogg.out.flush())
        .map_err(|e| e.to_string())?;
    if granule == 0 {
        return Err("в WebM нет аудиопакетов".into());
    }
    Ok(())
}

fn opus_head(channels: u8, pre_skip: u16, input_rate: u32) -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.push(1); // version
    head.push(channels.clamp(1, 2));
    head.extend(pre_skip.to_le_bytes());
    head.extend(input_rate.to_le_bytes());
    head.extend(0i16.to_le_bytes()); // output gain
    head.push(0); // channel mapping family
    head
}

fn opus_tags() -> Vec<u8> {
    let vendor = b"my-music-cli";
    let mut tags = b"OpusTags".to_vec();
    tags.extend((vendor.len() as u32).to_le_bytes());
    tags.extend(vendor);
    tags.extend(0u32.to_le_bytes());
    tags
}

/// Samples (at 48 kHz) in one Opus packet, from its TOC byte (RFC 6716 §3.1).
pub fn opus_packet_samples(packet: &[u8]) -> u64 {
    let Some(&toc) = packet.first() else {
        return 0;
    };
    let config = toc >> 3;
    // Frame length in 1/10 ms.
    let frame_tenths: u64 = match config {
        0..=11 => [100, 200, 400, 600][usize::from(config % 4)],
        12..=15 => [100, 200][usize::from(config % 2)],
        _ => [25, 50, 100, 200][usize::from(config % 4)],
    };
    let frames: u64 = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => packet.get(1).map_or(0, |b| u64::from(b & 0x3F)),
    };
    frames * frame_tenths * 48 / 10
}

const PAGE_BOS: u8 = 0x02;
const PAGE_EOS: u8 = 0x04;
const OGG_SERIAL: u32 = 0x6D79_6D63; // "mymc"

struct OggWriter<W: Write> {
    out: W,
    sequence: u32,
}

impl<W: Write> OggWriter<W> {
    fn new(out: W) -> Self {
        Self { out, sequence: 0 }
    }

    /// Writes one page holding whole packets (each must fit: callers keep ≤ 255 lacing values).
    fn page(&mut self, packets: &[&[u8]], granule: u64, flags: u8) -> std::io::Result<()> {
        let mut lacing = Vec::new();
        for packet in packets {
            lacing.extend(std::iter::repeat_n(255u8, packet.len() / 255));
            lacing.push((packet.len() % 255) as u8);
        }
        debug_assert!(lacing.len() <= 255);
        let mut page =
            Vec::with_capacity(27 + lacing.len() + packets.iter().map(|p| p.len()).sum::<usize>());
        page.extend(b"OggS");
        page.push(0);
        page.push(flags);
        page.extend(granule.to_le_bytes());
        page.extend(OGG_SERIAL.to_le_bytes());
        page.extend(self.sequence.to_le_bytes());
        page.extend([0u8; 4]); // CRC, filled below
        page.push(lacing.len() as u8);
        page.extend(&lacing);
        for packet in packets {
            page.extend(*packet);
        }
        let crc = ogg_crc(&page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        self.sequence += 1;
        self.out.write_all(&page)
    }
}

fn ogg_crc(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (i, entry) in table.iter_mut().enumerate() {
            let mut r = (i as u32) << 24;
            for _ in 0..8 {
                r = if r & 0x8000_0000 != 0 {
                    (r << 1) ^ 0x04C1_1DB7
                } else {
                    r << 1
                };
            }
            *entry = r;
        }
        table
    });
    data.iter().fold(0u32, |crc, &b| {
        (crc << 8) ^ table[(((crc >> 24) as u8) ^ b) as usize]
    })
}

// ---------------------------------------------------------------------------------------------
// Cover + tags

/// Downloads the thumbnail and turns it into a square JPEG cover (center crop, ≤ 1200 px).
pub fn fetch_cover(url: &str) -> Result<Vec<u8>, String> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent("term-player/0.1")
        .build()
        .new_agent();
    let mut resp = agent.get(url).call().map_err(|e| e.to_string())?;
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(20 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    square_jpeg(&bytes)
}

pub fn square_jpeg(image_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let img = image::load_from_memory(image_bytes).map_err(|e| e.to_string())?;
    let side = img.width().min(img.height());
    let mut square = img.crop_imm(
        (img.width() - side) / 2,
        (img.height() - side) / 2,
        side,
        side,
    );
    if side > 1200 {
        square = square.resize(1200, 1200, image::imageops::FilterType::Lanczos3);
    }
    let mut out = Vec::new();
    square
        .to_rgb8()
        .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
            &mut out, 92,
        ))
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Writes tags and (optionally) a front cover into an m4a / ogg / opus file.
pub fn write_tags(path: &Path, tags: &SavedTags, cover: Option<Vec<u8>>) -> Result<(), String> {
    let tagged = lofty::read_from_path(path).map_err(|e| e.to_string())?;
    let mut tag = tagged
        .primary_tag()
        .cloned()
        .unwrap_or_else(|| Tag::new(tagged.primary_tag_type()));
    if !tags.artist.is_empty() {
        tag.set_artist(tags.artist.clone());
    }
    if !tags.title.is_empty() {
        tag.set_title(tags.title.clone());
    }
    if !tags.album.is_empty() {
        tag.set_album(tags.album.clone());
    }
    if let Some(year) = tags.year {
        tag.insert_text(ItemKey::Year, year.to_string());
        tag.insert_text(ItemKey::RecordingDate, year.to_string());
    }
    if let Some(cover) = cover {
        tag.remove_picture_type(PictureType::CoverFront);
        tag.push_picture(
            Picture::unchecked(cover)
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Jpeg)
                .build(),
        );
    }
    tag.save_to_path(path, WriteOptions::default())
        .map_err(|e| e.to_string())
}

/// `name.webm` → `name.opus` next to it.
pub fn opus_path_for(webm: &Path) -> PathBuf {
    webm.with_extension("opus")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::audio::decode::{DecodeStep, TrackDecoder};
    use crate::core::types::{Playable, TrackSource};

    #[test]
    fn toc_byte_gives_the_packet_length() {
        assert_eq!(opus_packet_samples(&[0xF8]), 960); // CELT 20 ms, 1 frame
        assert_eq!(opus_packet_samples(&[0xF9]), 1920); // 2 frames
        assert_eq!(opus_packet_samples(&[0xFB, 0x03]), 2880); // 3 frames
        assert_eq!(opus_packet_samples(&[0x08]), 960); // SILK 20 ms
        assert_eq!(opus_packet_samples(&[0x18]), 2880); // SILK 60 ms
        assert_eq!(opus_packet_samples(&[0xE0]), 120); // CELT 2.5 ms
        assert_eq!(opus_packet_samples(&[]), 0);
    }

    #[test]
    fn ogg_crc_matches_the_spec_check_value() {
        // CRC-32/OGG of "123456789".
        assert_eq!(ogg_crc(b"123456789"), 0x89A1_897F);
    }

    #[test]
    fn square_cover_is_a_centered_jpeg() {
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(640, 360)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let jpeg = square_jpeg(&png).unwrap();
        let img = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (360, 360));
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    }

    /// Run by hand with a real YouTube WebM: MUSIC_CLI_WEBM=path cargo test real_webm
    #[test]
    fn real_webm_becomes_a_tagged_playable_opus_file() {
        let Some(src) = std::env::var_os("MUSIC_CLI_WEBM") else {
            return;
        };
        let src = PathBuf::from(src);
        let dst = std::env::temp_dir().join(format!("remux-{}.opus", std::process::id()));
        webm_opus_to_ogg(&src, &dst).unwrap();
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(64, 36)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let tags = SavedTags {
            artist: "Artist".into(),
            title: "Title".into(),
            album: "Album".into(),
            year: Some(2005),
        };
        write_tags(&dst, &tags, Some(square_jpeg(&png).unwrap())).unwrap();

        let read = lofty::read_from_path(&dst).unwrap();
        let tag = read.primary_tag().unwrap();
        assert_eq!(tag.artist().as_deref(), Some("Artist"));
        assert_eq!(tag.title().as_deref(), Some("Title"));
        assert_eq!(tag.album().as_deref(), Some("Album"));
        assert_eq!(tag.pictures().len(), 1);

        let playable = Playable {
            track_id: 1,
            source: TrackSource::Local(dst.clone()),
            title: String::new(),
            artist: String::new(),
            duration_ms: None,
        };
        let mut dec = TrackDecoder::open(&playable, 48_000, 2, None).unwrap();
        let mut frames = 0;
        loop {
            match dec.next_block(1) {
                DecodeStep::Block(b) => frames += b.valid_frames,
                DecodeStep::Eof => break,
                DecodeStep::Error(e) => panic!("{e}"),
            }
        }
        eprintln!(
            "decoded {:.2}s from {}",
            frames as f64 / 48_000.0,
            dst.display()
        );
        assert!(frames > 48_000);
        if std::env::var_os("MUSIC_CLI_KEEP").is_none() {
            let _ = std::fs::remove_file(dst);
        }
    }
}
