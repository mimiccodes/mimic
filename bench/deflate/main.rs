// deflate: about 3 MB of text-like words (from splitmix64) through zlib at
// level 6 and gzip at level 1, and both read back: DEFLATE (RFC 1951) with
// hash chains, lazy matching and stored, fixed or dynamic blocks, and an
// inflate decoding through tables, written here (no crates). Prints the
// input's length, the two compressed lengths, the length read back and the
// CRC-32 of each read. (main.c's code, and Mimic's runtime/mimic_deflate.c.)

const LEN_BASE: [u32; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u32; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u32; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DIST_EXTRA: [u32; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

// ---- checksums ----

fn crc_tables() -> Vec<[u32; 256]> {
    let mut t = vec![[0u32; 256]; 8];
    for i in 0..256u32 {
        let mut c = i;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB88320 ^ c >> 1 } else { c >> 1 };
        }
        t[0][i as usize] = c;
    }
    for k in 1..8 {
        for i in 0..256 {
            t[k][i] = t[k - 1][i] >> 8 ^ t[0][(t[k - 1][i] & 255) as usize];
        }
    }
    t
}

fn crc32(t: &[[u32; 256]], data: &[u8]) -> u32 {
    let mut crc = !0u32;
    let mut chunks = data.chunks_exact(8);
    for c in &mut chunks {
        let a = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) ^ crc;
        let b = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
        crc = t[7][(a & 255) as usize] ^ t[6][(a >> 8 & 255) as usize] ^ t[5][(a >> 16 & 255) as usize] ^ t[4][(a >> 24) as usize]
            ^ t[3][(b & 255) as usize] ^ t[2][(b >> 8 & 255) as usize] ^ t[1][(b >> 16 & 255) as usize] ^ t[0][(b >> 24) as usize];
    }
    for &x in chunks.remainder() {
        crc = t[0][((crc ^ x as u32) & 255) as usize] ^ crc >> 8;
    }
    !crc
}

// in runs of 3,808 bytes (neither sum passes 32 bits before the remainder)
fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for run in data.chunks(3808) {
        let k = run.len() as u32;
        let (mut sa, mut sb) = (0u32, 0u32);
        for (i, &x) in run.iter().enumerate() {
            sa += x as u32;
            sb += (k - i as u32) * x as u32;
        }
        b = (b + a * k + sb) % 65521;
        a = (a + sa) % 65521;
    }
    b << 16 | a
}

// ---- inflate ----

// an entry: bits 0-7 the code's length, 8-11 the extra bits, then what it
// is, bits 16-31 its value
const LIT: u32 = 0x1000;
const EOB: u32 = 0x2000;
const SUB: u32 = 0x4000;
const BAD: u32 = 0x8000;
const LBITS: u32 = 10;
const DBITS: u32 = 8;
const LSIZE: usize = (1 << LBITS) + 288 * 32;
const DSIZE: usize = (1 << DBITS) + 32 * 128;

fn reverse(c: u32, l: u32) -> u32 {
    let mut r = 0;
    for k in 0..l {
        r |= (c >> k & 1) << (l - 1 - k);
    }
    r
}

fn table(t: &mut [u32], tb: u32, lens: &[u8], info: &[u32]) -> Result<(), &'static str> {
    let mut count = [0i32; 16];
    let mut maxlen = 0;
    for &l in lens {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut left = 1i32;
    for l in 1..16 {
        left = (left << 1) - count[l];
        if left < 0 {
            return Err("a set of codes that is over-subscribed");
        }
        if count[l] != 0 {
            maxlen = l;
        }
    }
    if left > 0 && maxlen > 1 {
        return Err("a set of codes that is incomplete");
    }
    let mut next = [0u32; 16];
    let mut code = 0u32;
    for l in 1..16 {
        code = (code + count[l - 1] as u32) << 1;
        next[l] = code;
    }
    let top = 1usize << tb;
    let mut sub = [0u32; 1 << LBITS];
    for e in t[..top].iter_mut() {
        *e = BAD;
    }
    let mut codes = [0u32; 288];
    for (s, &l) in lens.iter().enumerate() {
        let l = l as u32;
        if l == 0 {
            continue;
        }
        let r = reverse(next[l as usize], l);
        next[l as usize] += 1;
        codes[s] = r;
        if l > tb {
            let pre = (r as usize) & (top - 1);
            sub[pre] = sub[pre].max(l - tb);
        }
    }
    let mut at = top;
    let mut off = [0usize; 1 << LBITS];
    for pre in 0..top {
        if sub[pre] != 0 {
            if at + (1 << sub[pre]) > t.len() {
                return Err("a set of codes too large");
            }
            off[pre] = at;
            t[pre] = SUB | (at as u32) << 16 | sub[pre];
            for e in t[at..at + (1 << sub[pre])].iter_mut() {
                *e = BAD;
            }
            at += 1 << sub[pre];
        }
    }
    for (s, &l) in lens.iter().enumerate() {
        let l = l as u32;
        if l == 0 {
            continue;
        }
        let r = codes[s];
        if l <= tb {
            let mut i = r as usize;
            while i < top {
                t[i] = info[s] | l;
                i += 1 << l;
            }
        } else {
            let pre = (r as usize) & (top - 1);
            let (sb, ll) = (sub[pre], l - tb);
            let mut i = (r >> tb) as usize;
            while i < 1 << sb {
                t[off[pre] + i] = info[s] | ll;
                i += 1 << ll;
            }
        }
    }
    Ok(())
}

struct Infos {
    lit: [u32; 288],
    dist: [u32; 32],
    cl: [u32; 19],
}

fn infos() -> Infos {
    let mut lit = [0u32; 288];
    for s in 0..256 {
        lit[s] = LIT | (s as u32) << 16;
    }
    lit[256] = EOB;
    for s in 257..286 {
        lit[s] = LEN_BASE[s - 257] << 16 | LEN_EXTRA[s - 257] << 8;
    }
    lit[286] = BAD;
    lit[287] = BAD;
    let mut dist = [0u32; 32];
    for s in 0..30 {
        dist[s] = DIST_BASE[s] << 16 | DIST_EXTRA[s] << 8;
    }
    dist[30] = BAD;
    dist[31] = BAD;
    let mut cl = [0u32; 19];
    for s in 0..19 {
        cl[s] = (s as u32) << 16;
    }
    Infos { lit, dist, cl }
}

struct In<'a> {
    data: &'a [u8],
    p: usize,
    bb: u64,
    bc: u32,
    over: u32,
    out: Vec<u8>, // the output, with 16 spare bytes past `len`
    len: usize,
    lt: Vec<u32>,
    dt: Vec<u32>,
}

impl<'a> In<'a> {
    fn refill(&mut self) {
        if self.data.len() - self.p >= 8 {
            let v = u64::from_le_bytes(self.data[self.p..self.p + 8].try_into().unwrap());
            self.bb |= v << self.bc;
            self.p += ((63 - self.bc) >> 3) as usize;
            self.bc |= 56;
        } else {
            while self.bc <= 56 {
                if self.p < self.data.len() {
                    self.bb |= (self.data[self.p] as u64) << self.bc;
                    self.p += 1;
                } else {
                    self.over += 1;
                }
                self.bc += 8;
            }
        }
    }

    fn short(&self) -> bool {
        self.bc < 8 * self.over
    }

    fn bits(&mut self, n: u32) -> u32 {
        let v = (self.bb & ((1u64 << n) - 1)) as u32;
        self.bb >>= n;
        self.bc -= n;
        v
    }

    fn grow(&mut self, need: usize) {
        if self.out.len() - self.len < need + 16 {
            let mut cap = self.out.len() * 2;
            while cap - self.len < need + 16 {
                cap *= 2;
            }
            self.out.resize(cap, 0);
        }
    }

    fn decode(&mut self, dist: bool) -> u32 {
        let (t, tb) = if dist { (&self.dt, DBITS) } else { (&self.lt, LBITS) };
        let mut e = t[(self.bb & ((1 << tb) - 1)) as usize];
        if e & SUB != 0 {
            self.bb >>= tb;
            self.bc -= tb;
            e = t[(e >> 16) as usize + (self.bb & ((1u64 << (e & 255)) - 1)) as usize];
        }
        self.bb >>= e & 255;
        self.bc -= e & 255;
        e
    }

    fn codes(&mut self) -> Result<(), &'static str> {
        let lmask = (1u64 << LBITS) - 1;
        loop {
            if self.out.len() - self.len < 258 + 16 {
                self.grow(258);
            }
            self.refill();
            let e = self.decode(false);
            if e & LIT != 0 {
                self.out[self.len] = (e >> 16) as u8;
                self.len += 1;
                let e2 = self.lt[(self.bb & lmask) as usize];
                if e2 & (LIT | SUB) == LIT {
                    self.bb >>= e2 & 255;
                    self.bc -= e2 & 255;
                    self.out[self.len] = (e2 >> 16) as u8;
                    self.len += 1;
                }
                if self.over != 0 && self.short() {
                    return Err("the data ends early");
                }
                continue;
            }
            if e & (EOB | BAD) != 0 {
                if self.short() {
                    return Err("the data ends early");
                }
                return if e & BAD != 0 { Err("an invalid length or literal code") } else { Ok(()) };
            }
            let n = ((e >> 16) + self.bits(e >> 8 & 15)) as usize;
            let d = self.decode(true);
            let dist = ((d >> 16) + self.bits(d >> 8 & 15)) as usize;
            if self.short() {
                return Err("the data ends early");
            }
            if d & BAD != 0 {
                return Err("an invalid distance code");
            }
            if dist > self.len {
                return Err("a distance back past the start of the data");
            }
            let o = self.len;
            let from = o - dist;
            self.len += n;
            let out = &mut self.out;
            if dist >= 8 {
                // eight bytes at a time, past the end into the spare bytes
                let mut k = 0;
                while k < n {
                    let mut w = [0u8; 8];
                    w.copy_from_slice(&out[from + k..from + k + 8]);
                    out[o + k..o + k + 8].copy_from_slice(&w);
                    k += 8;
                }
            } else if dist == 1 {
                let b = out[from];
                out[o..o + n].fill(b);
            } else {
                for k in 0..n {
                    out[o + k] = out[from + k];
                }
            }
        }
    }

    fn stored(&mut self) -> Result<(), &'static str> {
        self.bb >>= self.bc & 7;
        self.bc &= !7;
        if self.short() {
            return Err("the data ends early");
        }
        self.p -= (self.bc / 8 - self.over) as usize;
        self.bb = 0;
        self.bc = 0;
        self.over = 0;
        let d = self.data;
        if d.len() - self.p < 4 {
            return Err("the data ends early");
        }
        let n = d[self.p] as usize | (d[self.p + 1] as usize) << 8;
        let nn = d[self.p + 2] as usize | (d[self.p + 3] as usize) << 8;
        self.p += 4;
        if n != !nn & 0xFFFF {
            return Err("a stored block whose length does not match its complement");
        }
        if d.len() - self.p < n {
            return Err("the data ends early");
        }
        self.grow(n);
        self.out[self.len..self.len + n].copy_from_slice(&d[self.p..self.p + n]);
        self.len += n;
        self.p += n;
        Ok(())
    }

    fn fixed(&mut self, inf: &Infos) -> Result<(), &'static str> {
        let mut lens = [0u8; 320];
        for (i, l) in lens.iter_mut().enumerate() {
            *l = if i < 144 { 8 } else if i < 256 { 9 } else if i < 280 { 7 } else if i < 288 { 8 } else { 5 };
        }
        table(&mut self.lt, LBITS, &lens[..288], &inf.lit)?;
        table(&mut self.dt, DBITS, &lens[288..], &inf.dist)?;
        self.codes()
    }

    fn dynamic(&mut self, inf: &Infos) -> Result<(), &'static str> {
        self.refill();
        let nlit = self.bits(5) as usize + 257;
        let ndist = self.bits(5) as usize + 1;
        let ncl = self.bits(4) as usize + 4;
        if nlit > 286 || ndist > 30 {
            return Err("too many length or distance codes");
        }
        let mut cl = [0u8; 19];
        self.refill();
        for &o in &CL_ORDER[..ncl] {
            cl[o] = self.bits(3) as u8;
        }
        if self.short() {
            return Err("the data ends early");
        }
        let mut ct = vec![0u32; 1 << 7];
        table(&mut ct, 7, &cl, &inf.cl)?;
        let mut lens = [0u8; 286 + 30];
        let total = nlit + ndist;
        let mut at = 0;
        while at < total {
            self.refill();
            let mut e = ct[(self.bb & 127) as usize];
            self.bb >>= e & 255;
            self.bc -= e & 255;
            if e & BAD != 0 {
                return Err(if self.short() { "the data ends early" } else { "an invalid code-length code" });
            }
            e >>= 16;
            if e < 16 {
                lens[at] = e as u8;
                at += 1;
                continue;
            }
            let (v, rep) = if e == 16 {
                if at == 0 {
                    return Err("a repeated code length with none before it");
                }
                (lens[at - 1], 3 + self.bits(2) as usize)
            } else if e == 17 {
                (0, 3 + self.bits(3) as usize)
            } else {
                (0, 11 + self.bits(7) as usize)
            };
            if at + rep > total {
                return Err("code lengths past their count");
            }
            for l in &mut lens[at..at + rep] {
                *l = v;
            }
            at += rep;
        }
        if self.short() {
            return Err("the data ends early");
        }
        if lens[256] == 0 {
            return Err("a block with no end-of-block code");
        }
        table(&mut self.lt, LBITS, &lens[..nlit], &inf.lit)?;
        table(&mut self.dt, DBITS, &lens[nlit..total], &inf.dist)?;
        self.codes()
    }
}

// raw DEFLATE: the bytes, and how many of the input's it took
fn inflate(data: &[u8], hint: usize) -> Result<(Vec<u8>, usize), &'static str> {
    let inf = infos();
    let mut s = In { data, p: 0, bb: 0, bc: 0, over: 0, out: vec![0u8; hint.max(64) + 16], len: 0, lt: vec![0; LSIZE], dt: vec![0; DSIZE] };
    let mut last = false;
    while !last {
        s.refill();
        if s.short() {
            return Err("the data ends early");
        }
        last = s.bits(1) == 1;
        let kind = s.bits(2);
        if s.short() {
            return Err("the data ends early");
        }
        match kind {
            0 => s.stored()?,
            1 => s.fixed(&inf)?,
            2 => s.dynamic(&inf)?,
            _ => return Err("a block of type 3, which does not exist"),
        }
    }
    let used = s.p - (s.bc / 8 - s.over) as usize;
    s.out.truncate(s.len);
    Ok((s.out, used))
}

// ---- deflate ----

const WSIZE: usize = 32768;
const HBITS: u32 = 15;
const SYMS: usize = 16383;
const LEVELS: [[u32; 4]; 10] = [[0, 0, 0, 0], [4, 4, 8, 4], [4, 5, 16, 8], [4, 6, 32, 32], [4, 4, 16, 16], [8, 16, 32, 32], [8, 16, 128, 128], [8, 32, 128, 256], [32, 128, 258, 1024], [32, 258, 258, 4096]];

struct Out {
    out: Vec<u8>,
    bb: u64,
    bc: u32,
    sd: Vec<u16>,
    sl: Vec<u8>,
    lf: [u32; 286],
    df: [u32; 30],
    head: Vec<u32>,
    prev: Vec<u32>,
    len_sym: [u8; 256],
    dist_sym: [u8; 512],
}

fn lengths(freq: &[u32], limit: usize, lens: &mut [u8]) {
    let n = freq.len();
    lens.fill(0);
    let mut sym: Vec<usize> = (0..n).filter(|&s| freq[s] != 0).collect();
    let used = sym.len();
    if used < 2 {
        let a = if used == 1 { sym[0] } else { 0 };
        let b = if a == 0 { 1 } else { 0 };
        lens[a] = 1;
        lens[b] = 1;
        return;
    }
    sym.sort_by(|&x, &y| freq[x].cmp(&freq[y]).then(x.cmp(&y)));
    let mut w = vec![0u32; 2 * used];
    let mut parent = vec![0usize; 2 * used];
    for i in 0..used {
        w[i] = freq[sym[i]];
    }
    let (mut leaf, mut inner, mut made) = (0, used, used);
    for _ in 0..used - 1 {
        let mut pick = [0usize; 2];
        for p in &mut pick {
            if leaf < used && (inner >= made || w[leaf] <= w[inner]) {
                *p = leaf;
                leaf += 1;
            } else {
                *p = inner;
                inner += 1;
            }
        }
        w[made] = w[pick[0]] + w[pick[1]];
        parent[pick[0]] = made;
        parent[pick[1]] = made;
        made += 1;
    }
    let mut depth = vec![0usize; made];
    for i in (0..made - 1).rev() {
        depth[i] = depth[parent[i]] + 1;
    }
    let mut count = vec![0u32; 300];
    let mut maxd = 0;
    for &d in &depth[..used] {
        count[d] += 1;
        maxd = maxd.max(d);
    }
    if maxd > limit {
        for l in limit + 1..=maxd {
            count[limit] += count[l];
            count[l] = 0;
        }
        let mut total: u32 = (1..=limit).map(|l| count[l] << (limit - l)).sum();
        while total != 1 << limit {
            count[limit] -= 1;
            for l in (1..limit).rev() {
                if count[l] != 0 {
                    count[l] -= 1;
                    count[l + 1] += 2;
                    break;
                }
            }
            total -= 1;
        }
    }
    let mut i = 0;
    for l in (1..=limit.min(maxd)).rev() {
        for _ in 0..count[l] {
            lens[sym[i]] = l as u8;
            i += 1;
        }
    }
}

fn codes_of(lens: &[u8], codes: &mut [u16]) {
    let mut count = [0u32; 16];
    for &l in lens {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; 16];
    let mut code = 0;
    for l in 1..16 {
        code = (code + count[l - 1]) << 1;
        next[l] = code;
    }
    for (s, &l) in lens.iter().enumerate() {
        if l == 0 {
            codes[s] = 0;
            continue;
        }
        codes[s] = reverse(next[l as usize], l as u32) as u16;
        next[l as usize] += 1;
    }
}

fn fixed_lens() -> ([u8; 288], [u8; 30]) {
    let mut fl = [0u8; 288];
    for (i, l) in fl.iter_mut().enumerate() {
        *l = if i < 144 { 8 } else if i < 256 { 9 } else if i < 280 { 7 } else { 8 };
    }
    (fl, [5u8; 30])
}

impl Out {
    fn new(n: usize) -> Out {
        let mut len_sym = [0u8; 256];
        let mut dist_sym = [0u8; 512];
        for s in 0..28 {
            for k in 0..1u32 << LEN_EXTRA[s] {
                len_sym[(LEN_BASE[s] - 3 + k) as usize] = s as u8;
            }
        }
        len_sym[255] = 28;
        for s in 0..30 {
            for k in 0..1u32 << DIST_EXTRA[s] {
                let d = (DIST_BASE[s] - 1 + k) as usize;
                if d < 256 {
                    dist_sym[d] = s as u8;
                } else {
                    dist_sym[256 + (d >> 7)] = s as u8;
                }
            }
        }
        Out { out: Vec::with_capacity(n + n / 8 + 64), bb: 0, bc: 0, sd: Vec::with_capacity(SYMS), sl: Vec::with_capacity(SYMS), lf: [0; 286], df: [0; 30], head: vec![0; 1 << HBITS], prev: vec![0; WSIZE], len_sym, dist_sym }
    }

    fn dsym(&self, d: u32) -> usize {
        (if d <= 256 { self.dist_sym[d as usize - 1] } else { self.dist_sym[256 + ((d as usize - 1) >> 7)] }) as usize
    }

    fn put(&mut self, bits: u32, n: u32) {
        self.bb |= (bits as u64) << self.bc;
        self.bc += n;
        if self.bc >= 32 {
            self.out.extend_from_slice(&(self.bb as u32).to_le_bytes());
            self.bb >>= 32;
            self.bc -= 32;
        }
    }

    fn align(&mut self) {
        while self.bc > 0 {
            self.out.push(self.bb as u8);
            self.bb >>= 8;
            self.bc = self.bc.saturating_sub(8);
        }
        self.bb = 0;
    }

    fn put_syms(&mut self, ll: &[u8], lc: &[u16], dl: &[u8], dc: &[u16]) {
        for i in 0..self.sd.len() {
            let (d, v) = (self.sd[i] as u32, self.sl[i] as usize);
            if d == 0 {
                self.put(lc[v] as u32, ll[v] as u32);
                continue;
            }
            let s = self.len_sym[v] as usize;
            self.put(lc[257 + s] as u32, ll[257 + s] as u32);
            self.put(v as u32 + 3 - LEN_BASE[s], LEN_EXTRA[s]);
            let ds = self.dsym(d);
            self.put(dc[ds] as u32, dl[ds] as u32);
            self.put(d - DIST_BASE[ds], DIST_EXTRA[ds]);
        }
        self.put(lc[256] as u32, ll[256] as u32);
    }

    fn put_stored(&mut self, mut data: &[u8], last: bool) {
        loop {
            let k = data.len().min(65535);
            self.put(if last && k == data.len() { 1 } else { 0 }, 3);
            self.align();
            self.out.extend_from_slice(&[k as u8, (k >> 8) as u8, !k as u8, (!k >> 8) as u8]);
            self.out.extend_from_slice(&data[..k]);
            data = &data[k..];
            if data.is_empty() {
                break;
            }
        }
    }

    fn block(&mut self, data: &[u8], last: bool) {
        self.lf[256] = 1;
        let (mut ll, mut dl) = ([0u8; 286], [0u8; 30]);
        lengths(&self.lf, 15, &mut ll);
        lengths(&self.df, 15, &mut dl);
        let (fl, fd) = fixed_lens();
        let (mut dyn_, mut fix, mut extra) = (0u64, 0u64, 0u64);
        for s in 0..286 {
            dyn_ += self.lf[s] as u64 * ll[s] as u64;
            fix += self.lf[s] as u64 * fl[s] as u64;
            if s >= 257 {
                extra += self.lf[s] as u64 * LEN_EXTRA[s - 257] as u64;
            }
        }
        for s in 0..30 {
            dyn_ += self.df[s] as u64 * dl[s] as u64;
            fix += self.df[s] as u64 * 5;
            extra += self.df[s] as u64 * DIST_EXTRA[s] as u64;
        }
        let mut nlit = 286;
        while nlit > 257 && ll[nlit - 1] == 0 {
            nlit -= 1;
        }
        let mut ndist = 30;
        while ndist > 1 && dl[ndist - 1] == 0 {
            ndist -= 1;
        }
        let all: Vec<u8> = ll[..nlit].iter().chain(dl[..ndist].iter()).copied().collect();
        let total = all.len();
        let (mut rs, mut rx) = (Vec::new(), Vec::new());
        let mut cf = [0u32; 19];
        let mut k = 0;
        while k < total {
            let v = all[k];
            let mut run = 1;
            while k + run < total && all[k + run] == v {
                run += 1;
            }
            k += run;
            if v == 0 {
                while run >= 11 {
                    let r = run.min(138);
                    rs.push(18u8);
                    rx.push((r - 11) as u8);
                    cf[18] += 1;
                    run -= r;
                }
                if run >= 3 {
                    rs.push(17);
                    rx.push((run - 3) as u8);
                    cf[17] += 1;
                    run = 0;
                }
            } else {
                rs.push(v);
                rx.push(0);
                cf[v as usize] += 1;
                run -= 1;
                while run >= 3 {
                    let r = run.min(6);
                    rs.push(16);
                    rx.push((r - 3) as u8);
                    cf[16] += 1;
                    run -= r;
                }
            }
            for _ in 0..run {
                rs.push(v);
                rx.push(0);
                cf[v as usize] += 1;
            }
        }
        let mut cl = [0u8; 19];
        lengths(&cf, 7, &mut cl);
        let mut ncl = 19;
        while ncl > 4 && cl[CL_ORDER[ncl - 1]] == 0 {
            ncl -= 1;
        }
        let mut head = 5 + 5 + 4 + 3 * ncl as u64;
        for s in 0..19 {
            head += cf[s] as u64 * cl[s] as u64;
        }
        head += 2 * cf[16] as u64 + 3 * cf[17] as u64 + 7 * cf[18] as u64;
        let n = data.len() as u64;
        let dbits = 3 + head + dyn_ + extra;
        let fbits = 3 + fix + extra;
        let sbits = (n + 5 * (n / 65535 + 1)) * 8 + 10;
        let lastb = last as u32;
        if sbits <= dbits && sbits <= fbits {
            self.put_stored(data, last);
        } else if fbits <= dbits {
            let (mut lc, mut dc) = ([0u16; 288], [0u16; 30]);
            codes_of(&fl, &mut lc);
            codes_of(&fd, &mut dc);
            self.put(lastb | 1 << 1, 3);
            self.put_syms(&fl, &lc, &fd, &dc);
        } else {
            let (mut lc, mut dc, mut cc) = ([0u16; 286], [0u16; 30], [0u16; 19]);
            codes_of(&ll, &mut lc);
            codes_of(&dl, &mut dc);
            codes_of(&cl, &mut cc);
            self.put(lastb | 2 << 1, 3);
            self.put((nlit - 257) as u32, 5);
            self.put((ndist - 1) as u32, 5);
            self.put((ncl - 4) as u32, 4);
            for &o in &CL_ORDER[..ncl] {
                self.put(cl[o] as u32, 3);
            }
            for i in 0..rs.len() {
                let s = rs[i] as usize;
                self.put(cc[s] as u32, cl[s] as u32);
                if s >= 16 {
                    self.put(rx[i] as u32, if s == 16 { 2 } else if s == 17 { 3 } else { 7 });
                }
            }
            self.put_syms(&ll, &lc, &dl, &dc);
        }
        self.sd.clear();
        self.sl.clear();
        self.lf = [0; 286];
        self.df = [0; 30];
    }

    fn insert(&mut self, data: &[u8], pos: usize) {
        let v = data[pos] as u32 | (data[pos + 1] as u32) << 8 | (data[pos + 2] as u32) << 16;
        let h = (v.wrapping_mul(0x9E3779B1) >> (32 - HBITS)) as usize;
        self.prev[pos & (WSIZE - 1)] = self.head[h];
        self.head[h] = pos as u32;
    }

    #[allow(clippy::too_many_arguments)]
    fn longest(&self, data: &[u8], pos: usize, mut best: usize, dist: &mut u32, mut chain: u32, nice: usize) -> usize {
        let avail = data.len() - pos;
        let max = avail.min(258);
        let nice = nice.min(max);
        if best >= max {
            return 0;
        }
        let mut cand = self.prev[pos & (WSIZE - 1)];
        let (mut last, mut found) = (0u32, 0u32);
        let start2 = [data[pos], data[pos + 1]];
        let mut end2 = [data[pos + best - 1], data[pos + best]];
        while chain > 0 {
            chain -= 1;
            let d = (pos as u32).wrapping_sub(cand);
            if d.wrapping_sub(1) >= WSIZE as u32 || d <= last {
                break;
            }
            last = d;
            let there = pos - d as usize;
            if data[there + best - 1] == end2[0] && data[there + best] == end2[1] && data[there] == start2[0] && data[there + 1] == start2[1] {
                let a = &data[pos..pos + max];
                let b = &data[there..there + max];
                let mut l = 0;
                while l + 8 <= max {
                    let x = u64::from_le_bytes(a[l..l + 8].try_into().unwrap()) ^ u64::from_le_bytes(b[l..l + 8].try_into().unwrap());
                    if x != 0 {
                        l += (x.trailing_zeros() >> 3) as usize;
                        break;
                    }
                    l += 8;
                }
                if l + 8 > max {
                    while l < max && a[l] == b[l] {
                        l += 1;
                    }
                }
                if l > best {
                    best = l;
                    found = d;
                    if l >= nice {
                        break;
                    }
                    end2 = [data[pos + best - 1], data[pos + best]];
                }
            }
            cand = self.prev[cand as usize & (WSIZE - 1)];
        }
        *dist = found;
        if found != 0 { best } else { 0 }
    }

    fn lit(&mut self, b: u8) {
        self.sd.push(0);
        self.sl.push(b);
        self.lf[b as usize] += 1;
    }

    fn matched(&mut self, len: usize, dist: u32) {
        self.sd.push(dist as u16);
        self.sl.push((len - 3) as u8);
        self.lf[257 + self.len_sym[len - 3] as usize] += 1;
        let ds = self.dsym(dist);
        self.df[ds] += 1;
    }

    fn deflate(&mut self, data: &[u8], level: usize) {
        let n = data.len();
        if level == 0 {
            self.put_stored(data, true);
            self.align();
            return;
        }
        let [good, lazy, nice, chain] = LEVELS[level];
        let (lazy, nice) = (lazy as usize, nice as usize);
        let (mut start, mut pos) = (0usize, 0usize);
        let hashable = n.saturating_sub(2);
        if level <= 3 {
            while pos < n {
                let (mut len, mut dist) = (0, 0);
                if pos < hashable {
                    self.insert(data, pos);
                    len = self.longest(data, pos, 2, &mut dist, chain, nice);
                }
                if len >= 3 {
                    self.matched(len, dist);
                    let end = pos + len;
                    if len <= lazy {
                        for q in pos + 1..end.min(hashable) {
                            self.insert(data, q);
                        }
                    }
                    pos = end;
                } else {
                    self.lit(data[pos]);
                    pos += 1;
                }
                if self.sd.len() >= SYMS - 1 {
                    self.block(&data[start..pos], false);
                    start = pos;
                }
            }
        } else {
            let (mut plen, mut pdist, mut pending) = (0usize, 0u32, false);
            while pos < n {
                let (mut len, mut dist) = (0, 0);
                if pos < hashable {
                    self.insert(data, pos);
                    if plen < lazy {
                        let ch = if plen >= good as usize { chain >> 2 } else { chain };
                        len = self.longest(data, pos, plen.max(2), &mut dist, ch, nice);
                        if len == 3 && dist > 4096 {
                            len = 0;
                        }
                    }
                }
                if plen >= 3 && len <= plen {
                    self.matched(plen, pdist);
                    let end = pos - 1 + plen;
                    for q in pos + 1..end.min(hashable) {
                        self.insert(data, q);
                    }
                    pos = end;
                    plen = 0;
                    pending = false;
                } else {
                    if pending {
                        self.lit(data[pos - 1]);
                    }
                    pending = true;
                    plen = len;
                    pdist = dist;
                    pos += 1;
                }
                if self.sd.len() >= SYMS - 1 {
                    let upto = if pending { pos - 1 } else { pos };
                    self.block(&data[start..upto], false);
                    start = upto;
                }
            }
            if pending {
                self.lit(data[n - 1]);
            }
        }
        self.block(&data[start..], true);
        self.align();
    }
}

// ---- zlib and gzip ----

fn pack(crc: &[[u32; 256]], data: &[u8], level: usize, gz: bool) -> Vec<u8> {
    let mut z = Out::new(data.len());
    if gz {
        z.out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, if level == 9 { 2 } else if level == 1 { 4 } else { 0 }, 255]);
    } else {
        let flevel = if level < 2 { 0 } else if level < 6 { 1 } else if level == 6 { 2 } else { 3 };
        let mut h = 0x78u32 << 8 | flevel << 6;
        h += 31 - h % 31;
        z.out.extend_from_slice(&[(h >> 8) as u8, h as u8]);
    }
    z.deflate(data, level);
    if gz {
        z.out.extend_from_slice(&crc32(crc, data).to_le_bytes());
        z.out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    } else {
        z.out.extend_from_slice(&adler32(data).to_be_bytes());
    }
    z.out
}

fn unpack(crc: &[[u32; 256]], data: &[u8], gz: bool) -> Vec<u8> {
    let at = if gz { 10 } else { 2 };
    let n = data.len();
    let le32 = |p: usize| u32::from_le_bytes(data[p..p + 4].try_into().unwrap());
    let hint = if gz { le32(n - 4) as usize } else { (n - at) * 4 };
    let (out, used) = inflate(&data[at..], hint).unwrap_or_else(|e| panic!("{e}"));
    let at = at + used;
    if gz {
        assert!(n - at == 8 && le32(at) == crc32(crc, &out) && le32(at + 4) == out.len() as u32, "bad trailer");
    } else {
        assert!(n - at == 4 && u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) == adler32(&out), "bad trailer");
    }
    out
}

fn mix(v: u64) -> u64 {
    let mut x = v.wrapping_add(1).wrapping_mul(0x9E3779B97F4A7C15);
    x = (x ^ x >> 30).wrapping_mul(0xBF58476D1CE4E5B9);
    x = (x ^ x >> 27).wrapping_mul(0x94D049BB133111EB);
    (x ^ x >> 31) >> 1
}

fn main() {
    // 500,000 words, the short ones more often: word w (w0² / 1000 for w0
    // from 0 … 999) is 2 + w mod 7 letters, then a space or, one time in
    // ten, a newline
    let mut data = Vec::new();
    for j in 0..500000u64 {
        let w0 = mix(j) % 1000;
        let w = w0 * w0 / 1000;
        for k in 0..2 + w % 7 {
            data.push((97 + (w * 31 + k * 17 + w / 7) % 26) as u8);
        }
        data.push(if mix(j + 7777777) % 10 == 0 { 10 } else { 32 });
    }
    let crc = crc_tables();
    let z = pack(&crc, &data, 6, false);
    let g = pack(&crc, &data, 1, true);
    let back = unpack(&crc, &z, false);
    let back2 = unpack(&crc, &g, true);
    println!("{} {} {} {} {} {}", data.len(), z.len(), g.len(), back.len(), crc32(&crc, &back), crc32(&crc, &back2));
}
