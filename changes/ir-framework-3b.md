Changed
- The IR's ranges (`mimic_ir::facts`) also follow calls (the range of what a function gives for its arguments' ranges), the numbers of lists whose elements are known (a parameter's, a field's, a call's, a literal's) and the parts of tuples made in the function, to the fixed point: a number computed from these through an `if` or a loop now has a range as well.
