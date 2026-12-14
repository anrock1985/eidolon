//! Независимые фрагменты 32×32 блока, в каждом блоке 8×8 ячеек.
//! Потоки типа блока, числа слоёв, ошибок высоты, длинных ошибок и масок
//! разделены до Zstd. Словарь соседей начинается заново в каждом фрагменте.
use super::Result;

const BLOCKS: usize = 1024;
const MAX_WORDS: usize = 2_000_000;
pub(super) const MAX_FRAME: usize = BLOCKS + 65536 + 4 * MAX_WORDS;
const BAD: &str = "повреждён фрагмент геодаты";

pub(super) fn split(bytes: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut tiles = vec![Vec::new(); 64];
    let mut offset = 0;
    for x in 0..256 {
        let mut start = offset;
        for y in 0..256 {
            let tag = offset;
            offset += 1;
            match bytes.get(tag) {
                Some(0) => offset += 2,
                Some(1) => offset += 128,
                Some(2) => {
                    for _ in 0..64 {
                        let n = *bytes.get(offset).ok_or(BAD)?;
                        if n == 0 {
                            return Err(BAD.into());
                        }
                        offset += 1 + 2 * n as usize;
                    }
                }
                _ => return Err(BAD.into()),
            }
            // 32 соседних блока одной строки попадают в один фрагмент.
            if y % 32 == 31 {
                let tile = &mut tiles[(x / 32) * 8 + y / 32];
                if tile.len() + offset - start > MAX_FRAME {
                    return Err(BAD.into());
                }
                tile.extend_from_slice(bytes.get(start..offset).ok_or(BAD)?);
                start = offset;
            }
        }
    }
    if offset != bytes.len() {
        return Err("лишние данные после региона".into());
    }
    Ok(tiles)
}

#[derive(Default)]
pub(super) struct Predictor {
    columns: Vec<(u32, u8)>,
    heights: Vec<i32>,
}
impl Predictor {
    fn reset(&mut self) {
        self.columns.resize(257 * 257, (0, 0));
        self.heights.clear();
        self.heights.push(0);
    }
    fn height(&self, index: usize, level: usize) -> i32 {
        let (offset, count) = self.columns[index];
        self.heights[offset as usize + level.min(count.saturating_sub(1) as usize)]
    }
    fn predict(&self, index: usize, level: usize, layered: bool) -> i32 {
        let left = index - 257;
        let above = index - 1;
        if level > 0
            && (!layered
                || (self.columns[left].1 as usize <= level
                    && self.columns[above].1 as usize <= level))
        {
            return *self.heights.last().unwrap();
        }
        let layer = if layered { level } else { usize::MAX };
        let a = self.height(left, layer);
        let b = self.height(above, layer);
        if self.columns[left].1 == 0 || self.columns[above].1 == 0 {
            return a + b;
        }
        (a + b - self.height(left - 1, layer)).clamp(a.min(b), a.max(b))
    }
    fn finish(&mut self, index: usize, n: u8, flat: bool) {
        let start = self.heights.len() - n as usize;
        if flat {
            for dx in 0..8 {
                let row = index + dx * 257;
                self.columns[row..row + 8].fill((start as u32, 1));
            }
        } else {
            self.columns[index] = (start as u32, n);
        }
    }

    pub(super) fn encode(&mut self, raw: &[u8], layered: bool) -> Result<Vec<u8>> {
        self.reset();
        let mut tags = Vec::with_capacity(raw.len() + BLOCKS);
        let mut counts = Vec::new();
        let mut short = Vec::with_capacity(raw.len() / 2);
        let mut long = Vec::new();
        let mut masks = Vec::with_capacity(raw.len() / 2);
        let mut p = 0;
        for block in 0..BLOCKS {
            let kind = *raw.get(p).ok_or(BAD)?;
            tags.push(kind);
            p += 1;
            for cell in 0..if kind == 0 { 1 } else { 64 } {
                let index = position(block, cell);
                let mut n = 1;
                if kind == 2 {
                    n = *raw.get(p).ok_or(BAD)?;
                    counts.push(n);
                    p += 1;
                }
                if n == 0 || kind > 2 || short.len() + n as usize > MAX_WORDS {
                    return Err(BAD.into());
                }
                for layer in 0..n {
                    let value =
                        i16::from_le_bytes(raw.get(p..p + 2).ok_or(BAD)?.try_into().unwrap());
                    p += 2;
                    let delta =
                        i32::from(value >> 4) - self.predict(index, layer as usize, layered);
                    let code = ((delta << 1) ^ (delta >> 31)) as u16;
                    short.push(code.min(255) as u8);
                    if code >= 255 {
                        long.extend_from_slice(&code.to_le_bytes());
                    }
                    masks.push(value as u8 & 15);
                    self.heights
                        .push(i32::from(value >> if kind == 0 { 3 } else { 4 }));
                }
                self.finish(index, n, kind == 0);
            }
        }
        if p != raw.len() {
            return Err(BAD.into());
        }
        tags.extend(counts);
        tags.extend(short);
        tags.extend(long);
        tags.extend(masks);
        Ok(tags)
    }

    pub(super) fn decode(
        &mut self,
        bytes: &[u8],
        layered: bool,
        rows: &mut [Vec<u8>],
    ) -> Result<()> {
        self.reset();
        let tags = bytes.get(..BLOCKS).ok_or(BAD)?;
        let mut cells = 0;
        let mut words = 0;
        for tag in tags {
            match tag {
                0 => words += 1,
                1 => words += 64,
                2 => cells += 64,
                _ => return Err(BAD.into()),
            }
        }
        let counts = bytes.get(BLOCKS..BLOCKS + cells).ok_or(BAD)?;
        if counts.contains(&0) {
            return Err(BAD.into());
        }
        words += counts.iter().map(|&v| v as usize).sum::<usize>();
        let start = BLOCKS + cells;
        if words > MAX_WORDS || start + 2 * words > bytes.len() {
            return Err(BAD.into());
        }
        let mut sizes = counts.iter();
        let mut extra = start + words;
        let end = bytes.len() - words;
        let mut i = 0;
        for (block, &kind) in tags.iter().enumerate() {
            let row = &mut rows[block / 32];
            row.push(kind);
            for cell in 0..if kind == 0 { 1 } else { 64 } {
                let index = position(block, cell);
                let mut n = 1;
                if kind == 2 {
                    n = *sizes.next().ok_or(BAD)?;
                    row.push(n);
                }
                for layer in 0..n {
                    let mut code = bytes[start + i] as i32;
                    if code == 255 {
                        if extra + 2 > end {
                            return Err(BAD.into());
                        }
                        code = i32::from(u16::from_le_bytes([bytes[extra], bytes[extra + 1]]));
                        extra += 2;
                    }
                    let h =
                        self.predict(index, layer as usize, layered) + ((code >> 1) ^ -(code & 1));
                    let mask = bytes[end + i];
                    i += 1;
                    if !(-2048..2048).contains(&h) || mask > 15 {
                        return Err(BAD.into());
                    }
                    let value = ((h << 4) | i32::from(mask)) as i16;
                    row.extend_from_slice(&value.to_le_bytes());
                    self.heights
                        .push(if kind == 0 { i32::from(value >> 3) } else { h });
                }
                self.finish(index, n, kind == 0);
            }
        }
        if extra != end {
            return Err(BAD.into());
        }
        Ok(())
    }
}
fn position(block: usize, cell: usize) -> usize {
    (block / 32 * 8 + cell / 8 + 1) * 257 + block % 32 * 8 + cell % 8 + 1
}
