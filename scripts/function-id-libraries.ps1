# The MinGW libraries that the function ID databases of the payload are made of, for
# build-function-ids.ps1. The live Ghidra tests link programs with the same ones.
#
# Ghidra has no database for MinGW. Another GCC compiles most functions to other code, and so
# does the same one with other options, so there are several:
# - Up to 14 those of mingw-builds, which Rust distributes for its GNU target in small archives.
# - For 15 and 16 those of MSYS2, which deletes old packages, but the SDK of Git for Windows is
#   a repository with the files in them. And those of mingw-builds itself.
# All of these stay available. Pins with the same name and architecture make one database, which
# has a function that is the same in several libraries once.
@(
    @{ name = 'mingw6'; arch = 'x64'; archive = 'rust-mingw-1.45.0-x86_64-pc-windows-gnu.tar.xz'; size = 4401628
       sha256 = 'b88f64ee659df98434c024d7d47659a4649fcdd41956f71077c9652f7829ba14' }
    @{ name = 'mingw6'; arch = 'x86'; archive = 'rust-mingw-1.45.0-i686-pc-windows-gnu.tar.xz'; size = 4175660
       sha256 = '05dfa3e4ba44d448d446acd55f7d81bafcf3b786f5d7359c94eceb60b0484e59' }
    @{ name = 'mingw12'; arch = 'x64'; archive = 'rust-mingw-1.76.0-x86_64-pc-windows-gnu.tar.xz'; size = 4889740
       sha256 = 'a0d577150deefe8989a4f6f0ef47f4900ad8ea664507e2bab0d89301b39d60d8' }
    @{ name = 'mingw12'; arch = 'x86'; archive = 'rust-mingw-1.76.0-i686-pc-windows-gnu.tar.xz'; size = 4840252
       sha256 = '2abcb775a285a8c0bed0c7e425b435b27e8f98024909a0435b38e38f02b1f8d6' }
    @{ name = 'mingw14'; arch = 'x64'; archive = 'rust-mingw-1.92.0-x86_64-pc-windows-gnu.tar.xz'; size = 5471412
       sha256 = '2487737162915cf6f5addec5e3c472ed89e801bf163c6f6733d87806af44294e' }
    @{ name = 'mingw14'; arch = 'x86'; archive = 'rust-mingw-1.92.0-i686-pc-windows-gnu.tar.xz'; size = 5479208
       sha256 = '28b310203eeb6b9783edca5068167598bcbf6f0206a9015d19de539dfea359de' }
    @{ name = 'mingw16'; arch = 'x64'; url = 'https://raw.githubusercontent.com/git-for-windows/git-sdk-64/a180b0a9429550f1b8154e57304536779b78f152/mingw64/lib'
       gcc = 'gcc/x86_64-w64-mingw32/15.2.0'; sha256 = '71fd8599b4b30fa6ad464f5d3dc4278fec2d2e480098cd279c6ce3a5d470a2a3' }
    @{ name = 'mingw16'; arch = 'x86'; url = 'https://raw.githubusercontent.com/git-for-windows/git-sdk-32/822858ae4ad19bee9b7d28be4dc2ae2f8c68ad97/mingw32/lib'
       gcc = 'gcc/i686-w64-mingw32/15.2.0'; sha256 = 'c354d7cd061535b2131ee3381a03c89e0225b8cc74de7c7c964ca9824029a5e9' }
    @{ name = 'mingw16'; arch = 'x64'; url = 'https://raw.githubusercontent.com/git-for-windows/git-sdk-64/66f282cf2a60c1719162b8bfd89c54592dc673a9/ucrt64/lib'
       gcc = 'gcc/x86_64-w64-mingw32/16.2.0'; sha256 = '6d3008148fb1da0daa2b7ed5b09b5167b3ecf7e886f3618258f1c4d12065c84a' }
    @{ name = 'mingw16'; arch = 'x86'; url = 'https://raw.githubusercontent.com/git-for-windows/git-sdk-32/1ea5a6da6ab85611dd6bdaa0c01eea68a936978f/mingw32/lib'
       gcc = 'gcc/i686-w64-mingw32/16.2.0'; sha256 = '46e976cdca56e342cb976f9c73a09475c49720347dec37600957a521dd10f883' }
    @{ name = 'mingw16'; arch = 'x64'; archive = 'x86_64-15.2.0-release-posix-seh-msvcrt-rt_v13-rev1.7z'; size = 103355261
       url = 'https://github.com/niXman/mingw-builds-binaries/releases/download/15.2.0-rt_v13-rev1'
       sha256 = 'cd21f5b1fd07ca87aa02c6c48537eb8791a441393ca03f1b88ebce53987512c1' }
    @{ name = 'mingw16'; arch = 'x86'; archive = 'i686-15.2.0-release-posix-dwarf-msvcrt-rt_v13-rev1.7z'; size = 103657914
       url = 'https://github.com/niXman/mingw-builds-binaries/releases/download/15.2.0-rt_v13-rev1'
       sha256 = '5ca81788dfede89c76d0ce0b55d73aa305c1583a974c4036c238d94d00bffb37' }
    @{ name = 'mingw16'; arch = 'x64'; archive = 'x86_64-16.2.0-release-posix-seh-ucrt-rt_v14-rev1.7z'; size = 107890935
       url = 'https://github.com/niXman/mingw-builds-binaries/releases/download/16.2.0-rt_v14-rev1'
       sha256 = '26788998d615856a915e1eeacb0854fce87bc608fa9a0c16f96bcbfdcf3415c0' }
    @{ name = 'mingw16'; arch = 'x86'; archive = 'i686-16.2.0-release-posix-dwarf-ucrt-rt_v14-rev1.7z'; size = 109438620
       url = 'https://github.com/niXman/mingw-builds-binaries/releases/download/16.2.0-rt_v14-rev1'
       sha256 = 'f060413ae25d008797a50670b3a5c44055ab3e99af9bbe595135e29c71f9ac6a' }
)
