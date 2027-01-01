**Research track** (approved by the owner, 2026-12-30), alongside 0.5. Each starts with a prototype that must show its gain before it is built:

* Algorithms and data structures substituted: a `find` in a loop becoming a hash index, a sort followed by taking k a partial sort, a list used as a set or a queue stored as one. Begun only once the second sealed held-out set exists, its rewrites shown on programs not written for them.
* Specialisation while running: the IR kept in the binary, hot functions compiled again in the background for the values they see. Only when asked for, never in signed releases.
* The hottest loops superoptimised, the result cached per CPU.
* Speculative parallelism: loops run in parallel and checked for conflicts, run again in order where one is found.
