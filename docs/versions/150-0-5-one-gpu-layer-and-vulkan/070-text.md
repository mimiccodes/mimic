**Research track** (approved by the owner, 2026-12-30), alongside 0.5. Each starts with a prototype that must show its gain before it is built:

* Algorithms and data structures substituted: a `find` in a loop becoming a hash index, a sort followed by taking k a partial sort, a list used as a set or a queue stored as one. Begun only once the second sealed held-out set exists, its rewrites shown on programs not written for them.
* Specialisation while running: the IR kept in the binary, hot functions compiled again in the background for the values they see. Only when asked for, never in signed releases.
* The hottest loops superoptimised, the result cached per CPU.
* Speculative parallelism: loops run in parallel and checked for conflicts, run again in order where one is found.
* Contracts proven when compiling (approved by the owner, 2027-01-01): `requires`, `ensures` and index bounds proven by an SMT solver, with no proof written by the programmer; a proven check removed, one not proven kept at run time, with the counterexample shown when the solver finds one. Built on the one analysis framework (0.4.11, 0.4.12); integer and length facts first. If the prototype shows its gain, it enters the language in 0.12.0. Proofs written by hand (dependent types and tactics) are not planned: only as an opt-in later, if users writing critical code ask for them.
