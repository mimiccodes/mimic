### 0.4.4 audit (2026-12-10)

Everything planned for 0.4.4 (its row above, and the rows of [gaps.md](gaps.md) whose version names 0.4.4), checked against `dev` at 4edcb29: the commits since the `v0.4.3` tag (#212 to #374), their tests and the gap rows. **Done** means the plan's words are met; **Partial** says what is left; **Moved** only where the owner approved the move. In all: 28 done, 5 moved (four with the owner's approval on 2026-12-18); of the 13 gap rows in the second table, 9 done, 4 moved (2026-12-18).

**The speed goal.** The held-out set on one core, `dev` 4edcb29 (2026-12-10): geometric mean 1.42× C on Linux, 1.40–1.41× on macOS, 1.41× on Windows; the slowest program 2.87× (`brackets` on Linux, `sudokucheck` on macOS). That is within the stage's closing target (1.5× geometric mean, no program above 3×, on every system), from 3.61× at 0.4.3. The margin is thin: the slowest program is 0.13× under the line, and held-out programs that run 30 to 60 ms moved 20 to 40% between runs on the shared macOS runners (#374 now times C and Mimic in turns). The target belongs to the stage's close (0.4.13), so it has to hold until then.

| Item | Status | Evidence, and what is left |
|---|---|---|
