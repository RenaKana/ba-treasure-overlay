"""Cell encoding and crop dimensions used by the exported graphs."""

S = 64
P = 32
STATES = ("unknown", "empty", "completed", "fragment", "blocked")
COVER, EMPTY, DONE, FRAGMENT, BLOCKED = range(len(STATES))
