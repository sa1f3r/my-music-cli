//! A plain (non-fragmented) M4A from the audio of a fragmented MP4 stream, without re-encoding:
//! the sample description (`stsd`, with the AAC config) is copied from the stream's init
//! segment, the samples are written into one `mdat` as they arrive (nothing is held in memory
//! but their sizes), and a minimal sample table after them points at the data.
//! Players and tag editors that dislike fragmented files read the result like any iTunes file.

use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;

/// What the init segment gives a muxer.
pub struct InitInfo {
    /// The whole `stsd` box, header included.
    pub stsd: Vec<u8>,
    /// `mdhd` timescale of the audio track.
    pub timescale: u32,
}

/// `(type, body)` of each box in `data`.
fn boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8], &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        if rest.len() < 8 {
            return None;
        }
        let size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = rest[4..8].try_into().unwrap();
        let (header, size) = match size {
            1 if rest.len() >= 16 => (
                16,
                u64::from_be_bytes(rest[8..16].try_into().unwrap()) as usize,
            ),
            0 => (8, rest.len()),
            n => (8, n),
        };
        if size < header || size > rest.len() {
            return None;
        }
        let whole = &rest[..size];
        rest = &rest[size..];
        Some((kind, &whole[header..], whole))
    })
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<(&'a [u8], &'a [u8])> {
    boxes(data)
        .find(|(k, _, _)| k == kind)
        .map(|(_, body, whole)| (body, whole))
}

pub fn parse_init(init: &[u8]) -> Result<InitInfo, String> {
    let (moov, _) = child(init, b"moov").ok_or("В init-сегменте нет moov")?;
    for (kind, trak, _) in boxes(moov) {
        if &kind != b"trak" {
            continue;
        }
        let Some((mdia, _)) = child(trak, b"mdia") else {
            continue;
        };
        let is_audio = child(mdia, b"hdlr").is_some_and(|(h, _)| h.get(8..12) == Some(b"soun"));
        if !is_audio {
            continue;
        }
        let (mdhd, _) = child(mdia, b"mdhd").ok_or("Нет mdhd")?;
        let timescale = match mdhd.first() {
            Some(1) => mdhd.get(20..24),
            _ => mdhd.get(12..16),
        }
        .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
        .filter(|&t| t > 0)
        .ok_or("Некорректный mdhd")?;
        let stsd = child(mdia, b"minf")
            .and_then(|(minf, _)| child(minf, b"stbl"))
            .and_then(|(stbl, _)| child(stbl, b"stsd"))
            .map(|(_, whole)| whole.to_vec())
            .ok_or("Нет описания аудио (stsd)")?;
        return Ok(InitInfo { stsd, timescale });
    }
    Err("В init-сегменте нет аудиодорожки".into())
}

fn put_box(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
}

fn full_box(out: &mut Vec<u8>, kind: &[u8; 4], version_flags: u32, body: &[u8]) {
    let mut inner = version_flags.to_be_bytes().to_vec();
    inner.extend_from_slice(body);
    put_box(out, kind, &inner);
}

const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

fn be(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn moov(info: &InitInfo, sizes: &[u32], durations: &[u32], mdat_data_offset: u32) -> Vec<u8> {
    let duration: u64 = durations.iter().map(|&d| u64::from(d)).sum();
    let duration = duration.min(u64::from(u32::MAX)) as u32;
    let ts = info.timescale;

    let mut mvhd = be(&[0, 0, ts, duration, 0x0001_0000]);
    mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
    mvhd.extend_from_slice(&[0; 10]);
    mvhd.extend(be(&MATRIX));
    mvhd.extend_from_slice(&[0; 24]);
    mvhd.extend(be(&[2]));

    let mut tkhd = be(&[0, 0, 1, 0, duration, 0, 0]);
    tkhd.extend_from_slice(&[0, 0, 0, 0, 0x01, 0x00, 0, 0]); // layer, group, volume, reserved
    tkhd.extend(be(&MATRIX));
    tkhd.extend(be(&[0, 0]));

    let mut mdhd = be(&[0, 0, ts, duration]);
    mdhd.extend_from_slice(&0x55C4u16.to_be_bytes()); // "und"
    mdhd.extend_from_slice(&[0, 0]);

    let mut hdlr = be(&[0]);
    hdlr.extend_from_slice(b"soun");
    hdlr.extend_from_slice(&[0; 12]);
    hdlr.extend_from_slice(b"SoundHandler\0");

    // Durations, run-length coded.
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &duration in durations {
        match runs.last_mut() {
            Some((count, delta)) if *delta == duration => *count += 1,
            _ => runs.push((1, duration)),
        }
    }
    let mut stts = be(&[runs.len() as u32]);
    for (count, delta) in &runs {
        stts.extend(be(&[*count, *delta]));
    }
    let stsc = be(&[1, 1, sizes.len() as u32, 1]);
    let mut stsz = be(&[0, sizes.len() as u32]);
    stsz.extend(be(sizes));
    let stco = be(&[1, mdat_data_offset]);

    let mut stbl = info.stsd.clone();
    full_box(&mut stbl, b"stts", 0, &stts);
    full_box(&mut stbl, b"stsc", 0, &stsc);
    full_box(&mut stbl, b"stsz", 0, &stsz);
    full_box(&mut stbl, b"stco", 0, &stco);

    let mut dref = be(&[1]);
    full_box(&mut dref, b"url ", 1, &[]);
    let mut dinf = Vec::new();
    full_box(&mut dinf, b"dref", 0, &dref);

    let mut minf = Vec::new();
    full_box(&mut minf, b"smhd", 0, &[0, 0, 0, 0]);
    put_box(&mut minf, b"dinf", &dinf);
    put_box(&mut minf, b"stbl", &stbl);

    let mut mdia = Vec::new();
    full_box(&mut mdia, b"mdhd", 0, &mdhd);
    full_box(&mut mdia, b"hdlr", 0, &hdlr);
    put_box(&mut mdia, b"minf", &minf);

    let mut trak = Vec::new();
    full_box(&mut trak, b"tkhd", 0x7, &tkhd);
    put_box(&mut trak, b"mdia", &mdia);

    let mut body = Vec::new();
    full_box(&mut body, b"mvhd", 0, &mvhd);
    put_box(&mut body, b"trak", &trak);
    let mut out = Vec::new();
    put_box(&mut out, b"moov", &body);
    out
}

/// Writes an M4A sample by sample; [`M4aWriter::finish`] completes the file.
pub struct M4aWriter {
    file: io::BufWriter<std::fs::File>,
    info: InitInfo,
    data_offset: u64,
    data_len: u64,
    sizes: Vec<u32>,
    durations: Vec<u32>,
}

const FTYP: &[u8] = b"M4A \0\0\x02\0M4A mp42isom";

impl M4aWriter {
    pub fn create(path: &Path, info: InitInfo) -> io::Result<Self> {
        let mut file = io::BufWriter::new(std::fs::File::create(path)?);
        let mut head = Vec::new();
        put_box(&mut head, b"ftyp", FTYP);
        // mdat size is patched in by `finish`.
        head.extend_from_slice(&[0, 0, 0, 0]);
        head.extend_from_slice(b"mdat");
        file.write_all(&head)?;
        Ok(Self {
            file,
            info,
            data_offset: head.len() as u64,
            data_len: 0,
            sizes: Vec::new(),
            durations: Vec::new(),
        })
    }

    pub fn push(&mut self, data: &[u8], duration: u32) -> io::Result<()> {
        if self.data_len + data.len() as u64 + self.data_offset > u64::from(u32::MAX) {
            return Err(io::Error::other("Трек слишком большой для m4a"));
        }
        self.file.write_all(data)?;
        self.data_len += data.len() as u64;
        self.sizes.push(data.len() as u32);
        self.durations.push(duration);
        Ok(())
    }

    pub fn samples(&self) -> usize {
        self.sizes.len()
    }

    pub fn finish(mut self) -> io::Result<()> {
        let moov = moov(
            &self.info,
            &self.sizes,
            &self.durations,
            self.data_offset as u32,
        );
        self.file.write_all(&moov)?;
        let mdat_size = (self.data_len + 8) as u32;
        self.file.seek(SeekFrom::Start(self.data_offset - 8))?;
        self.file.write_all(&mdat_size.to_be_bytes())?;
        self.file.flush()?;
        self.file.get_ref().sync_all()
    }
}
