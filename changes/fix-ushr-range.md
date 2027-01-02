Fixed
- `x >>> k` of a number that may be negative was assumed to stay below `i64::MAX >> k`, one bit short of its real largest value `u64::MAX >> k` (`¯1 >>> 62` is 3, not at most 1); a comparison or index check decided from that range could be wrong.
