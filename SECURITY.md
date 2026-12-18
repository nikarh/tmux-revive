# Security

tmux-revive reads what runs in your panes (from `/proc`) and writes it to files, and a restore runs commands taken
from those files. Security issues include: a save readable by other users, a save or a crafted file under the save
directory that makes a restore run something other than what the pane ran (quoting, escaping), reading another
user's processes or files, and a downloaded binary (the TPM plugin's) that isn't checked against the release
signature.

Please report them privately, through
[GitHub's vulnerability reporting](https://github.com/nikarh/tmux-revive/security/advisories/new), not in a public
issue.
