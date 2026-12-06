# Legacy Docker FPK

This directory is the older Docker-image-based FPK prototype. Its manifest and
`cmd/` scripts predate the fnpack 1.2.3 layout and are kept only for historical
reference.

Use `../fnos/` for current fnOS releases. It packages a native Linux binary,
ships the required nine lifecycle scripts, and produces separate x86 / ARM FPKs
without requiring Docker on the NAS.
