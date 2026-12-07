Changed
- In a map over `lo ‥ hi`, the checks of a list read by an index made from captured values (`b[k - i]` in a polynomial product) are made once, before the loop, with those values themselves rather than the looser range known when compiling. The check no longer fails where it need not, and the loop takes its fast, vectorised version: the held-out `polynomial` retires 36% fewer instructions.
