//! Private, versioned font inventory cache. Lengths are checked against remaining input
//! before allocation; malformed, truncated, or foreign-platform caches are misses.
use super::{CachedFile, Face};
use std::collections::BTreeMap;
use std::path::PathBuf;

const MAGIC: &[u8] = if cfg!(windows) {
    b"OKFONT\x02W"
} else {
    b"OKFONT\x02U"
};

pub(super) fn encode(cache: &BTreeMap<PathBuf, CachedFile>) -> Vec<u8> {
    fn count(out: &mut Vec<u8>, n: usize) {
        out.extend_from_slice(
            &u32::try_from(n)
                .expect("font cache field exceeds u32")
                .to_le_bytes(),
        );
    }
    fn string(out: &mut Vec<u8>, s: &str) {
        count(out, s.len());
        out.extend_from_slice(s.as_bytes());
    }
    let mut out = MAGIC.to_vec();
    count(&mut out, cache.len());
    for (path, file) in cache {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let bytes = path.as_os_str().as_bytes();
            count(&mut out, bytes.len());
            out.extend_from_slice(bytes);
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<_> = path.as_os_str().encode_wide().collect();
            count(&mut out, wide.len() * 2);
            for unit in wide {
                out.extend_from_slice(&unit.to_le_bytes());
            }
        }
        out.extend_from_slice(&file.len.to_le_bytes());
        out.extend_from_slice(&file.modified.to_le_bytes());
        count(&mut out, file.faces.len());
        for face in &file.faces {
            out.extend_from_slice(&face.index.to_le_bytes());
            out.extend_from_slice(&face.weight.to_le_bytes());
            out.extend_from_slice(&face.stretch.to_le_bytes());
            out.push(u8::from(face.italic));
            count(&mut out, face.families.len());
            for family in &face.families {
                string(&mut out, family);
            }
            count(&mut out, face.coverage.len());
            for (start, end) in &face.coverage {
                out.extend_from_slice(&start.to_le_bytes());
                out.extend_from_slice(&end.to_le_bytes());
            }
        }
    }
    out
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (value, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(value)
    }
    fn number<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.number()?))
    }
    fn count(&mut self, minimum: usize) -> Option<usize> {
        let count = self.u32()? as usize;
        (count <= self.0.len() / minimum).then_some(count)
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = self.count(1)?;
        self.take(len)
    }
}

pub(super) fn decode(bytes: &[u8]) -> Option<BTreeMap<PathBuf, CachedFile>> {
    let mut input = Reader(bytes);
    if input.take(MAGIC.len())? != MAGIC {
        return None;
    }
    let count = input.count(32)?;
    let mut cache = BTreeMap::new();
    for _ in 0..count {
        let bytes = input.bytes()?;
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStrExt;
            PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
        };
        #[cfg(windows)]
        let path = {
            use std::os::windows::ffi::OsStringExt;
            if bytes.len() % 2 != 0 {
                return None;
            }
            let wide: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes(*b))
                .collect();
            PathBuf::from(std::ffi::OsString::from_wide(&wide))
        };
        let len = u64::from_le_bytes(input.number()?);
        let modified = u128::from_le_bytes(input.number()?);
        let count = input.count(21)?;
        let mut faces = Vec::new();
        for _ in 0..count {
            let index = input.u32()?;
            let weight = i32::from_le_bytes(input.number()?);
            let stretch = i32::from_le_bytes(input.number()?);
            let italic = match input.take(1)?[0] {
                0 => false,
                1 => true,
                _ => return None,
            };
            let count = input.count(4)?;
            let mut families = Vec::new();
            for _ in 0..count {
                families.push(std::str::from_utf8(input.bytes()?).ok()?.to_owned());
            }
            let count = input.count(8)?;
            let mut coverage = Vec::new();
            for _ in 0..count {
                let start = input.u32()?;
                let end = input.u32()?;
                if start > end
                    || end > 0x10ffff
                    || coverage
                        .last()
                        .is_some_and(|&(_, previous)| previous >= start)
                {
                    return None;
                }
                coverage.push((start, end));
            }
            faces.push(Face {
                path: path.clone(),
                index,
                families,
                weight,
                stretch,
                italic,
                coverage,
            });
        }
        if cache
            .insert(
                path,
                CachedFile {
                    len,
                    modified,
                    faces,
                },
            )
            .is_some()
        {
            return None;
        }
    }
    input.0.is_empty().then_some(cache)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_round_trip_and_corruption_rejection() {
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStringExt;
            PathBuf::from(std::ffi::OsString::from_vec(
                b"fonts/non-utf8-\xff.ttf".to_vec(),
            ))
        };
        #[cfg(windows)]
        let path = PathBuf::from("C:\\fonts\\example.ttf");
        let mut cache = BTreeMap::new();
        cache.insert(
            path.clone(),
            CachedFile {
                len: 1234,
                modified: 5678,
                faces: vec![Face {
                    path: path.clone(),
                    index: 2,
                    families: vec!["Example العربيّة".into()],
                    weight: 700,
                    stretch: 85,
                    italic: true,
                    coverage: vec![(32, 126), (0x600, 0x6ff)],
                }],
            },
        );
        let bytes = encode(&cache);
        let decoded = decode(&bytes).unwrap();
        let file = &decoded[&path];
        assert_eq!(file.len, 1234);
        assert_eq!(file.modified, 5678);
        let face = &file.faces[0];
        assert_eq!(face.path, path);
        assert_eq!(face.index, 2);
        assert_eq!(face.families, ["Example العربيّة"]);
        assert_eq!((face.weight, face.stretch, face.italic), (700, 85, true));
        assert_eq!(face.coverage, [(32, 126), (0x600, 0x6ff)]);
        assert_eq!(encode(&decoded), bytes);
        for end in 0..bytes.len() {
            assert!(decode(&bytes[..end]).is_none());
        }
        let mut corrupt = bytes.clone();
        corrupt[6] = 0xff; // Unsupported version.
        assert!(decode(&corrupt).is_none());
        let mut corrupt = bytes.clone();
        corrupt[MAGIC.len()..MAGIC.len() + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&corrupt).is_none());
        let mut trailing = bytes;
        trailing.push(0);
        assert!(decode(&trailing).is_none());
    }
}
