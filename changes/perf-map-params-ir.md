Changed
- Functions taking or holding a map (`fn bump(m: [i64: i64], k: i64) -> [i64: i64]`, `let mut m: [str: i64] = [:]`) are compiled by the Mimic IR: a map given to a function and given back (`m = bump(m, k)`) moves on at its last use and changes in place instead of being copied at each call (100,000 calls on 5,000 keys: 12 s to 0.01 s).
- In the IR, `m[k] = v` on a map of numbers or truth values is a put in place where the map is held once, and `m[k] = … m[k] …` (a count, `m[k] += v`) looks the key up once, as on the old path.
