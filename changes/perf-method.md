Added
- The held-out set's report gives each program's median ratio to C with a 95% confidence interval, and the geometric mean of the medians with its own interval, next to the best ratio.
- `bench/run.py --system-cc` also builds the C versions with the system's own C compiler and reports Mimic and the baseline C against it; the held-out workflow uses it.
- Every benchmark table ends with how it was measured: date, machine, CPU, cores, memory, operating system, commit, compiler versions and flags, and the method (also under `setup` in `--json`).
- `aws-heldout.yml` measures the held-out set for a release on a dedicated AWS machine, with a published Mimic, many rounds per program; the machine ends with the job.
- `bench/run.py --span` and `--most-runs` set how long each benchmark is timed in turns.
