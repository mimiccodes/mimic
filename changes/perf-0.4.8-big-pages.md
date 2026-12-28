Changed
- Lists of 2 MB or more now ask Linux for 2 MB pages (it was 4 MB), and for the whole of their block, as glibc's own setting does: each 4 KB page of a new block had been faulted in and zeroed on first use. `qoi`'s encoded bytes (1.5 to 3 MB) and its decoded pixels, grown 2, 4 then 8 MB each round, were under the old mark or only partly in it.
