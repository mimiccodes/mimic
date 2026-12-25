// LU decomposition with partial pivoting of a 1,000 × 1,000 matrix of
// numbers from -1 to 1 (from splitmix64), then a x = b solved with it for
// b = a x0, x0 = (i mod 7) - 3: the sum of x rounded, how many of x round
// to x0, and log10 |det a| (from U's diagonal) × 1000, rounded.
fn mix(v: u64) -> u64 {
    let mut x = v.wrapping_add(1).wrapping_mul(0x9E3779B97F4A7C15);
    x = (x ^ x >> 30).wrapping_mul(0xBF58476D1CE4E5B9);
    x = (x ^ x >> 27).wrapping_mul(0x94D049BB133111EB);
    (x ^ x >> 31) >> 1
}

fn main() {
    let n = 1000usize;
    let mut a = vec![0.0f64; n * n];
    for i in 0..n {
        for j in 0..n {
            a[i * n + j] = ((mix((i * n + j) as u64) % 2001) as i64 - 1000) as f64 / 1000.0;
        }
    }
    let x0: Vec<f64> = (0..n).map(|i| (i % 7) as f64 - 3.0).collect();
    let b: Vec<f64> = (0..n).map(|i| (0..n).map(|j| a[i * n + j] * x0[j]).sum()).collect();
    // the factors in place: L below the diagonal, U on and above it
    let mut perm: Vec<usize> = (0..n).collect();
    for k in 0..n {
        let mut p = k;
        for i in k + 1..n {
            if a[i * n + k].abs() > a[p * n + k].abs() {
                p = i;
            }
        }
        if p != k {
            for c in 0..n {
                a.swap(k * n + c, p * n + c);
            }
            perm.swap(k, p);
        }
        let (top, rest) = a.split_at_mut((k + 1) * n);
        let rk = &top[k * n..];
        for row in rest.chunks_exact_mut(n) {
            let l = row[k] / rk[k];
            row[k] = l;
            for c in k + 1..n {
                row[c] -= l * rk[c];
            }
        }
    }
    let mut x = vec![0.0f64; n];
    for i in 0..n {
        let mut s = b[perm[i]];
        for c in 0..i {
            s -= a[i * n + c] * x[c];
        }
        x[i] = s;
    }
    for i in (0..n).rev() {
        let mut s = x[i];
        for c in i + 1..n {
            s -= a[i * n + c] * x[c];
        }
        x[i] = s / a[i * n + i];
    }
    let (mut sum, mut ok, mut ld) = (0i64, 0i64, 0.0f64);
    for i in 0..n {
        let r = x[i].round() as i64;
        sum += r;
        ok += (r == x0[i] as i64) as i64;
        ld += a[i * n + i].abs().log10();
    }
    println!("{} {} {}", sum, ok, (ld * 1000.0).round() as i64);
}
