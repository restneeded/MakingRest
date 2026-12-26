# A Unity Mono game in miniature

`Assembly-CSharp.dll` has nested and generic classes, interfaces, static fields, constants,
and inherited members. `UnityEngine.CoreModule.dll` stands in for the Unity assembly its
classes derive from. Neither contains any of Unity's code.

The offsets the tests expect are what Unity's `mono-2.0-bdwgc.dll` reports for these files
through `mono_field_get_offset`.

To build them again, from this folder with the .NET SDK's Roslyn compiler:

```
$csc = "dotnet <sdk>/Roslyn/bincore/csc.dll"
$flags = "-nologo -langversion:7.3 -noconfig -nostdlib -target:library -optimize -deterministic -debug- -r:<framework>/mscorlib.dll"
csc $flags -out:UnityEngine.CoreModule.dll UnityEngine.CoreModule.cs
csc $flags -r:UnityEngine.CoreModule.dll -out:Assembly-CSharp.dll Assembly-CSharp.cs
```
