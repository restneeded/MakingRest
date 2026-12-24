# Windows x64 sysroot for the bundled clang build. Stages headers under include/ and
# import libs under lib/ so `makingrest-wb build` needs no Visual Studio or Windows SDK.
# Only arch = "x64" is supported; this directory has no x86 or arm64 import libraries.
