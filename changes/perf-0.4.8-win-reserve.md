Changed
- On Windows, a list of a megabyte or more let go keeps its memory (two at most, up to 64 MB each) for the next such list that fits: each page of a fresh one was committed and zeroed by the system anew, so a list made again and again of the same size (`qoi` decodes into a fresh 6 MB list each round) paid that every time.
