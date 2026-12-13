Fixed
- `aws-profile.yml` builds its C with the system's compiler and Mimic natively (it installs build-essential), says loudly which builds failed, and fails when nothing was built or counted.
- The AWS stop job's usage line counts a machine of under a minute as one minute (billed so) instead of 0, and knows the price of `c8a.xlarge`.
