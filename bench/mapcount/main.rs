// mapcount: a map of whole numbers to whole numbers (std's HashMap):
// 2,000,000 keys (mix(i) % 200,003, from splitmix64) counted, each adding
// i % 7 + 1; then keys q * 7 % 400,000 for q below 1,000,000 looked up.
// Prints the distinct keys, the sum of the totals, how many lookups found
// their key and the sum of what they found.

use std::collections::HashMap;

fn mix(v: i64) -> i64 {
    let mut x = (v as u64 + 1).wrapping_mul(0x9E3779B97F4A7C15);
    x = (x ^ x >> 30).wrapping_mul(0xBF58476D1CE4E5B9);
    x = (x ^ x >> 27).wrapping_mul(0x94D049BB133111EB);
    ((x ^ x >> 31) >> 1) as i64
}

fn main() {
    let mut m: HashMap<i64, i64> = HashMap::new();
    for i in 0..2_000_000i64 {
        *m.entry(mix(i) % 200003).or_insert(0) += i % 7 + 1;
    }
    let (mut found, mut got) = (0i64, 0i64);
    for q in 0..1_000_000i64 {
        if let Some(v) = m.get(&(q * 7 % 400000)) {
            found += 1;
            got += v;
        }
    }
    println!("{} {} {} {}", m.len(), m.values().sum::<i64>(), found, got);
}
