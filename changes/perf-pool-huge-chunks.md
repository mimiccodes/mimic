Changed
- On Linux, a thread that has used a megabyte of one size of small blocks gets them in chunks of 4 MB on 2 MB pages, as big lists already are: far fewer page faults for programs making millions of small values (texts, tuples, short lists).
