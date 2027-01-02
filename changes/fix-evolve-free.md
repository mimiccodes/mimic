Fixed
- A step of `evolve` or `settle` that ends with a new record built from a field of another (`K { k: s.k + 1, ways: w.ways }`, `w` an inner `evolve` started from `s.ways`) no longer frees a list still in use (0.4.8 to 0.4.9: a debug build stopped with "a value was retained after it was freed", a release build could abort). A record that only starts a loop keeping it in registers is not made; a list it was lent is now held where the record is written, as a made record holds it, not only when the loop starts, after its owner may have let it go (`tests/fixtures/run/records_seed_lent.mim`).

Gaps
- set gaps | A step of `evolve` that ends with a new record | **Now:** fixed in 0.4.10.<br>2027-01-02: found on `dev` at 0a8ee6b0; ✅ 0.4.10 (fix-evolve-free): the seed record's lent lists held where it is written (`run/records_seed_lent`)
