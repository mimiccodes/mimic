// gridcheck: 400,000 9 × 9 grids, each a sudoku pattern with its digits
// turned by a random number of places, a third of them with two cells
// (anywhere) traded, checked: every row, column and 3 × 3 box must hold
// 1 … 9 once (sorted, it is 1 … 9). Prints how many grids are sudokus.

fn lcg(x: u64) -> u64 {
    x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407) >> 1
}

fn pattern(r: i64, c: i64, t: i64) -> i64 {
    (3 * (r % 3) + r / 3 + c + t) % 9 + 1
}

fn once_each(xs: &[i64; 9]) -> bool {
    let mut s = *xs;
    s.sort_unstable();
    s.iter().enumerate().all(|(i, &v)| v == i as i64 + 1)
}

fn sudoku(g: &[[i64; 9]; 9]) -> bool {
    g.iter().all(once_each)
        && (0..9).all(|c| once_each(&std::array::from_fn(|r| g[r][c])))
        && (0..9).all(|b| once_each(&std::array::from_fn(|i| g[3 * (b / 3) + i / 3][3 * (b % 3) + i % 3])))
}

fn main() {
    let mut x: u64 = 7;
    let mut good: i64 = 0;
    for _ in 0..400000 {
        let x1 = lcg(x);
        let t = (x1 % 9) as i64;
        let mut g = [[0i64; 9]; 9];
        for r in 0..9 {
            for c in 0..9 {
                g[r][c] = pattern(r as i64, c as i64, t);
            }
        }
        let x2 = lcg(x1);
        if x2 % 3 == 0 {
            let (p, q) = (((x2 >> 8) % 81) as usize, ((x2 >> 20) % 81) as usize);
            let (a, b) = (g[p / 9][p % 9], g[q / 9][q % 9]);
            g[p / 9][p % 9] = b;
            g[q / 9][q % 9] = a;
        }
        good += sudoku(&g) as i64;
        x = x2;
    }
    println!("{}", good);
}
