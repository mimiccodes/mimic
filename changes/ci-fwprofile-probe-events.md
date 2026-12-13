Fixed
- `tools/fwprofile.py` (aws-profile) tries each event alone first and leaves out the ones the machine cannot count (listing both in the summary), counts in groups of four (cycles, instructions and two more), and counts a group again ungrouped when the group as a whole is refused.
