//! houdini's packed geometry. .bgeo is json written as bytes, .bgeo.sc is that
//! cut into blosc pieces, lz4 inside, behind the mark "scf1"

const MAX_PLAIN: usize = 256 << 20;
const MAX_VALUES: usize = 20_000_000;
const MAX_DEPTH: usize = 64;

const DAMAGED: &str = "the file is damaged";
const UNREAD: &str = "geometry packed in a way that cannot be read";

/// json with maps kept as lists of keys and values, as .geo writes most of them
pub enum Node {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Node>),
    /// an array of one kind of number
    Numbers(Vec<f64>),
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
    let (head, rest) = data.split_at_checked(n).ok_or(DAMAGED)?;
    *data = rest;
    Ok(head)
}

fn little(data: &mut &[u8], n: usize) -> Result<u64, String> {
    Ok(take(data, n)?
        .iter()
        .rev()
        .fold(0, |v, &b| v << 8 | u64::from(b)))
}

/// the chunks one after another, then a list of where they are, which is not needed
pub fn unpack(file: &[u8]) -> Result<Vec<u8>, String> {
    if !file.starts_with(b"scf1") {
        return Err("not a compressed geometry file".into());
    }
    if !file.ends_with(b"1fcs") {
        return Err("the file is cut short".into());
    }
    let mut rest = file.get(12..).ok_or(DAMAGED)?;
    let mut out = Vec::new();
    // a chunk starts with the versions of blosc and lz4, the list with zero
    while rest.starts_with(&[2, 1]) {
        let mut head = take(&mut rest, 16)?;
        take(&mut head, 2)?;
        let flags = little(&mut head, 1)?;
        let width = little(&mut head, 1)? as usize;
        let plain = little(&mut head, 4)? as usize;
        let block = little(&mut head, 4)? as usize;
        let packed = little(&mut head, 4)? as usize;
        let body = take(&mut rest, packed.checked_sub(16).ok_or(DAMAGED)?)?;
        let start = out.len();
        if plain > MAX_PLAIN - start {
            return Err("too large to read".into());
        }
        out.resize(start + plain, 0);
        chunk(body, flags, width, block, &mut out[start..])?;
    }
    Ok(out)
}

const SHUFFLED: u64 = 0x1;
const STORED: u64 = 0x2;
const BIT_SHUFFLED: u64 = 0x4;
const NOT_SPLIT: u64 = 0x10;

fn chunk(
    body: &[u8],
    flags: u64,
    width: usize,
    block: usize,
    out: &mut [u8],
) -> Result<(), String> {
    if flags & STORED != 0 {
        out.copy_from_slice(body.get(..out.len()).ok_or(DAMAGED)?);
        return Ok(());
    }
    if flags & BIT_SHUFFLED != 0 || flags >> 5 != 1 {
        return Err(UNREAD.into());
    }
    if block == 0 || width == 0 {
        return Err(DAMAGED.into());
    }
    let whole = out.len();
    let mut scratch = Vec::new();
    for (i, out) in out.chunks_mut(block.min(MAX_PLAIN)).enumerate() {
        // where each block starts, counted from the start of the chunk header
        let mut at = body.get(i * 4..).ok_or(DAMAGED)?;
        let at = (little(&mut at, 4)? as usize)
            .checked_sub(16)
            .ok_or(DAMAGED)?;
        let mut data = body.get(at..).ok_or(DAMAGED)?;
        // a full block is packed as one stream for each byte of a value
        let short = out.len() < block && !whole.is_multiple_of(block);
        let split = flags & NOT_SPLIT == 0 && width <= 16 && block / width >= 128 && !short;
        let streams = if split { width } else { 1 };
        if out.len() % streams != 0 {
            return Err(DAMAGED.into());
        }
        scratch.clear();
        scratch.resize(out.len(), 0);
        for part in scratch.chunks_mut(out.len() / streams) {
            let size = little(&mut data, 4)? as usize;
            let packed = take(&mut data, size)?;
            if size == part.len() {
                part.copy_from_slice(packed);
            } else if lz4_flex::block::decompress_into(packed, part).ok() != Some(part.len()) {
                return Err(DAMAGED.into());
            }
        }
        out.copy_from_slice(&scratch);
        if flags & SHUFFLED != 0 && width > 1 {
            let count = out.len() / width;
            for (i, byte) in out[..count * width].iter_mut().enumerate() {
                *byte = scratch[i % width * count + i / width];
            }
        }
    }
    Ok(())
}

// the marks of binary json
const OPEN_LIST: u8 = b'[';
const CLOSE_LIST: u8 = b']';
const OPEN_MAP: u8 = b'{';
const CLOSE_MAP: u8 = b'}';
const BOOL: u8 = 0x10;
const DEFINE: u8 = 0x2b;
const REFER: u8 = 0x26;
const FORGET: u8 = 0x2d;
const STRING: u8 = 0x27;
const FALSE: u8 = 0x30;
const TRUE: u8 = 0x31;
const UNIFORM: u8 = 0x40;

struct Binary<'a> {
    data: &'a [u8],
    /// strings that are written once and then named by a number
    strings: std::collections::HashMap<u64, String>,
    values: usize,
}

impl Binary<'_> {
    fn byte(&mut self) -> Result<u8, String> {
        Ok(take(&mut self.data, 1)?[0])
    }

    fn length(&mut self) -> Result<u64, String> {
        match self.byte()? {
            0xf2 => little(&mut self.data, 2),
            0xf4 => little(&mut self.data, 4),
            0xf8 => little(&mut self.data, 8),
            n if n < 0xf1 => Ok(n.into()),
            _ => Err(DAMAGED.into()),
        }
    }

    fn text(&mut self) -> Result<String, String> {
        let n = usize::try_from(self.length()?).map_err(|_| DAMAGED)?;
        Ok(String::from_utf8_lossy(take(&mut self.data, n)?).into_owned())
    }

    /// the next mark, after any string definitions
    fn mark(&mut self) -> Result<u8, String> {
        loop {
            match self.byte()? {
                DEFINE => {
                    let id = self.length()?;
                    let text = self.text()?;
                    self.count(1)?;
                    self.strings.insert(id, text);
                }
                FORGET => {
                    let id = self.length()?;
                    self.strings.remove(&id);
                }
                // separators carry nothing
                b',' | b':' => {}
                mark => return Ok(mark),
            }
        }
    }

    fn count(&mut self, n: usize) -> Result<(), String> {
        self.values = self.values.saturating_add(n);
        if self.values > MAX_VALUES {
            return Err("too large to read".into());
        }
        Ok(())
    }

    fn value(&mut self, mark: u8, depth: usize) -> Result<Node, String> {
        self.count(1)?;
        Ok(match mark {
            0 => Node::Null,
            OPEN_LIST | OPEN_MAP => {
                if depth > MAX_DEPTH {
                    return Err(DAMAGED.into());
                }
                let end = if mark == OPEN_LIST {
                    CLOSE_LIST
                } else {
                    CLOSE_MAP
                };
                let mut list = Vec::new();
                loop {
                    match self.mark()? {
                        next if next == end => break,
                        next => list.push(self.value(next, depth + 1)?),
                    }
                }
                Node::List(list)
            }
            BOOL => Node::Bool(self.byte()? != 0),
            FALSE => Node::Bool(false),
            TRUE => Node::Bool(true),
            STRING => Node::Text(self.text()?),
            REFER => {
                let id = self.length()?;
                let text = self.strings.get(&id).ok_or(DAMAGED)?.clone();
                self.count(text.len() / 32)?;
                Node::Text(text)
            }
            UNIFORM => self.uniform()?,
            kind => Node::Number(self.number(kind)?),
        })
    }

    fn number(&mut self, kind: u8) -> Result<f64, String> {
        let size = size_of(kind)?;
        let raw = little(&mut self.data, size)?;
        Ok(number(kind, raw))
    }

    /// a kind, a count and the values with no marks between them
    fn uniform(&mut self) -> Result<Node, String> {
        let kind = self.byte()?;
        let n = usize::try_from(self.length()?).map_err(|_| DAMAGED)?;
        self.count(n)?;
        if kind == BOOL {
            // bits, packed into words of 32
            let words = take(&mut self.data, n.div_ceil(32) * 4)?;
            let bit = |i: usize| words[i / 8] >> (i % 8) & 1;
            return Ok(Node::Numbers((0..n).map(|i| bit(i).into()).collect()));
        }
        if kind == STRING {
            return Ok(Node::List(
                (0..n)
                    .map(|_| self.text().map(Node::Text))
                    .collect::<Result<_, _>>()?,
            ));
        }
        let size = size_of(kind)?;
        let raw = take(&mut self.data, n.checked_mul(size).ok_or(DAMAGED)?)?;
        let values = raw.chunks_exact(size).map(|mut v| {
            let raw = little(&mut v, size).unwrap_or_default();
            number(kind, raw)
        });
        Ok(Node::Numbers(values.collect()))
    }
}

fn size_of(kind: u8) -> Result<usize, String> {
    Ok(match kind {
        0x11 | 0x21 => 1,
        0x12 | 0x18 | 0x22 => 2,
        0x13 | 0x19 => 4,
        0x14 | 0x1a => 8,
        _ => return Err(DAMAGED.into()),
    })
}

fn number(kind: u8, raw: u64) -> f64 {
    match kind {
        0x11 => f64::from(raw as u8 as i8),
        0x12 => f64::from(raw as u16 as i16),
        0x13 => f64::from(raw as u32 as i32),
        0x14 => raw as i64 as f64,
        0x18 => half(raw as u16),
        0x19 => f64::from(f32::from_bits(raw as u32)),
        0x1a => f64::from_bits(raw),
        _ => raw as f64,
    }
}

fn half(bits: u16) -> f64 {
    let sign = if bits >> 15 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from(bits >> 10 & 31);
    let fraction = f64::from(bits & 1023) / 1024.0;
    sign * match exponent {
        0 => fraction * 2f64.powi(-14),
        31 if fraction == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        e => (1.0 + fraction) * 2f64.powi(e - 15),
    }
}

/// the whole of a binary json file
pub fn parse(data: &[u8]) -> Result<Node, String> {
    // the mark 0x7f and the word "bJSN" the way this machine writes it
    let data = data
        .strip_prefix(b"\x7fNSJb")
        .ok_or("not a readable .bgeo file")?;
    let mut binary = Binary {
        data,
        strings: Default::default(),
        values: 0,
    };
    let mark = binary.mark()?;
    binary.value(mark, 0)
}
