Changed
- Windows: a list of a megabyte or more has address space of its own and grows in place (`push`, `concat` onto it), where the system heap moved and copied it at every doubling.
