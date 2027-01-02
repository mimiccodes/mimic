Changed
- The plan: the compiler binary is not built in a second version for x86-64-v3; measured, the gain is about 1% of instructions (10k-line check) and within the noise in wall time, and arm64 Macs already get a compiler made for Apple M1.
