# Ironshield client sources

- Upstream: https://github.com/broodyxd/ironshield-analysis
- Pinned commit: `bdd1e531c3ede7190792c37d1dbfe1d320950729`
- Files: upstream `tvk.c` vendored as `tvk.cpp` for the payload's C++ toolchain, plus `tvk.h` and `LICENSE`
- License: MIT, copyright Han Seoa 한서아

These files provide the Ironshield tvk.sys user-mode client, including its encrypted IOCTL protocol. They are used only by the generated External cheat's optional Ironshield runtime driver adapter, not by MakingRest's analysis-time memory provider.

The packaged `tvk.sys` is signed IRONMACE Ironshield 1.0.0.167 from Dark and Darker Hotfix #126 on IRONMACE's CDN. Its SHA-256 is `cdd14e7149b6aaf64885dc2ec18e52f8fd472555e2c768766251f9df177cbd4f`. See `USAGE.md` for optional service installation and removal.
