// headers: 400,000 TCP/IP packets (IPv4 and TCP headers with options of
// 0 to 12 bytes, a payload of 0 to 63 bytes; every field from splitmix64),
// each built, then all of them parsed 25 times: the version, header
// lengths, total length, flags, addresses, ports and sequence number read,
// the payload's first byte added. Prints the number of bytes made and a
// checksum of every field parsed.

const N: i64 = 400_000;
const ROUNDS: usize = 25;

fn mix(v: i64) -> i64 {
    let mut x = (v as u64 + 1).wrapping_mul(0x9E3779B97F4A7C15);
    x = (x ^ x >> 30).wrapping_mul(0xBF58476D1CE4E5B9);
    x = (x ^ x >> 27).wrapping_mul(0x94D049BB133111EB);
    ((x ^ x >> 31) >> 1) as i64
}

fn build(out: &mut Vec<u8>, i: i64) {
    let (r, s) = (mix(i), mix(i + 1000000007));
    let (ihl, off, plen) = (5 + (r & 3), 5 + (r >> 2 & 3), r >> 4 & 63);
    let total = 4 * (ihl + off) + plen;
    out.push((4 << 4 | ihl) as u8);
    out.push(0);
    out.extend_from_slice(&(total as u16).to_be_bytes());
    out.extend_from_slice(&((i & 65535) as u16).to_be_bytes());
    out.extend_from_slice(&(2u16 << 13).to_be_bytes());
    out.extend_from_slice(&[64, 6, 0, 0]);
    out.extend_from_slice(&((s & 0xFFFFFFFF) as u32).to_be_bytes());
    out.extend_from_slice(&((s >> 32) as u32).to_be_bytes());
    out.extend((0..4 * (ihl - 5)).map(|k| (k + 1) as u8));
    out.extend_from_slice(&((r >> 10 & 65535) as u16).to_be_bytes());
    out.extend_from_slice(&((r >> 26 & 65535) as u16).to_be_bytes());
    out.extend_from_slice(&((r >> 30 & 0xFFFFFFFF) as u32).to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&((off << 12 | (r >> 42 & 511)) as u16).to_be_bytes());
    out.extend_from_slice(&[255, 255, 0, 0, 0, 0]);
    out.extend((0..4 * (off - 5)).map(|k| (2 * k + 1) as u8));
    out.extend((0..plen).map(|k| ((i + k) & 255) as u8));
}

fn get16(d: &[u8], at: usize) -> i64 {
    u16::from_be_bytes([d[at], d[at + 1]]) as i64
}

fn get32(d: &[u8], at: usize) -> i64 {
    u32::from_be_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]]) as i64
}

fn parse(d: &[u8]) -> i64 {
    if d.len() < 20 || d[0] >> 4 != 4 {
        return -1;
    }
    let ihl = (d[0] & 15) as i64;
    let (total, frag) = (get16(d, 2), get16(d, 6) & 0x1FFF);
    if d[9] != 6 || ihl < 5 || (d.len() as i64) < 4 * ihl + 20 {
        return -1;
    }
    let (src, dst) = (get32(d, 12), get32(d, 16));
    let t = &d[4 * ihl as usize..];
    let (sport, dport, seq) = (get16(t, 0), get16(t, 2), get32(t, 4));
    let w = get16(t, 12);
    let (off, flags) = (w >> 12, w & 511);
    let plen = total - 4 * (ihl + off);
    if off < 5 || plen < 0 || 4 * (ihl + off) + plen != d.len() as i64 || frag != 0 {
        return -1;
    }
    let first = if plen > 0 { t[4 * off as usize] as i64 } else { 0 };
    (src ^ dst) + sport * 3 + dport * 5 + seq + flags * 7 + total + first
}

fn main() {
    let mut buf = Vec::with_capacity(N as usize * 90);
    let mut at = vec![0usize];
    for i in 0..N {
        build(&mut buf, i);
        at.push(buf.len());
    }
    println!("{}", buf.len());
    let mut sum = 0i64;
    for _ in 0..ROUNDS {
        let s: i64 = at.windows(2).map(|w| parse(&buf[w[0]..w[1]])).sum();
        sum = (sum + s) % 1000000000000007;
    }
    println!("{sum}");
}
