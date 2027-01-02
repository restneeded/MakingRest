# Bundled licenses

All payload rows ship. During staging `scripts/build-payload.ps1` copies each tool's
redistributed license, copying, notice, EULA, and copyright files into per-tool folders
under this directory. It also copies MakingRest's own `LICENSE` and `NOTICE`.

A downloaded row with no license file in its release asset must have a pinned notice under
`licenses/upstream/`; staging fails otherwise. `dumper7-NOTICE.txt` intentionally records
that the pinned Dumper-7 source and release contain no upstream license file rather than
inventing a license grant. Cpp2IL is built from source, so its license is pinned there as well as
copied from the source into its tool folder. The licenses of UnityPy and its packages are in its tool
folder, and the one of the LZ4 library, which the lz4 package does not have, is pinned there.
The license of RenderDoc is in its tool folder.
