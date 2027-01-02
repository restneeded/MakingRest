"""Checks unity_assets.py against synthetic Unity files.

    python.exe -I -B test_unity_assets.py <folder of unity_assets.py> <fixtures/unity> [--write]

The fixtures are made here, from nothing of a game. Each has its input and the JSON that
unity_assets.py makes of it, which the Rust tests read. This fails when either is not what is
committed. --write writes them again. build-unitypy.ps1 runs this on what it builds.
"""

import json
import lzma
import os
import random
import struct
import subprocess
import sys
import tempfile
import zlib

TOOL, FIXTURES = (os.path.abspath(path) for path in sys.argv[1:3])
WRITE = "--write" in sys.argv[3:]
sys.path.append(TOOL)

import unity_assets  # noqa: E402
import lz4.block  # noqa: E402
from UnityPy.helpers import TypeTreeHelper  # noqa: E402
from UnityPy.helpers.Tpk import get_typetree_node  # noqa: E402
from UnityPy.helpers.UnityVersion import UnityVersion  # noqa: E402
from UnityPy.streams import EndianBinaryReader, EndianBinaryWriter  # noqa: E402

UNITY = "2022.3.10f1"
WINDOWS = 19
GAME_OBJECT, TRANSFORM, MATERIAL, MESH, AVATAR, ANIMATOR, SKINNED_MESH_RENDERER, RECT_TRANSFORM = 1, 4, 21, 43, 90, 95, 137, 224
ANIMATION_CLIP = 74


def ptr(path_id, file_id=0):
    return {"m_FileID": file_id, "m_PathID": path_id}


def game_object(name, components=(), active=True):
    return {
        "m_Component": [{"component": ptr(one)} for one in components],
        "m_Layer": 0,
        "m_Name": name,
        "m_Tag": 0,
        "m_IsActive": active,
    }


def transform(owner, father=0, children=(), position=(0, 0, 0), rotation=(0, 0, 0, 1), scale=(1, 1, 1)):
    return {
        "m_GameObject": ptr(owner),
        "m_LocalRotation": dict(zip("xyzw", rotation)),
        "m_LocalPosition": dict(zip("xyz", position)),
        "m_LocalScale": dict(zip("xyz", scale)),
        "m_ConstrainProportionsScale": False,
        "m_Children": [one if isinstance(one, dict) else ptr(one) for one in children],
        "m_Father": father if isinstance(father, dict) else ptr(father),
    }


def tree_of(class_id, version=UNITY):
    node = get_typetree_node(class_id, UnityVersion.from_str(version))
    for index, one in enumerate(node.traverse()):
        one.m_Index = index
        one.m_TypeFlags = one.m_TypeFlags or 0
        one.m_MetaFlag = one.m_MetaFlag or 0
        one.m_RefTypeHash = 0
    return node


def blank(node):
    """A value of the type with nothing in it."""
    if node.m_Type == "string":
        return ""
    if node.m_Type == "TypelessData":
        return b""
    if node.m_Type in TypeTreeHelper.FUNCTION_READ_MAP:
        return 0
    if node.m_Children[0].m_Type == "Array":
        return []
    return {child.m_Name: blank(child) for child in node.m_Children}


def filled(node):
    """A value of the type with one entry in each list, and no number that is zero."""
    if node.m_Type == "string":
        return "other"
    if node.m_Type == "TypelessData":
        return b"data!"
    if node.m_Type in TypeTreeHelper.FUNCTION_READ_MAP:
        return 1
    if node.m_Children[0].m_Type == "Array":
        return [filled(node.m_Children[0].m_Children[1])]
    return {child.m_Name: filled(child) for child in node.m_Children}


def renderer(owner, mesh, bones, root=0):
    return {
        **blank(tree_of(SKINNED_MESH_RENDERER)),
        "m_GameObject": ptr(owner),
        "m_Mesh": ptr(mesh),
        "m_Bones": [one if isinstance(one, dict) else ptr(one) for one in bones],
        "m_RootBone": ptr(root),
    }


def animator(owner, avatar_id):
    return {
        **blank(tree_of(ANIMATOR)),
        "m_GameObject": ptr(owner),
        "m_Avatar": ptr(avatar_id),
    }


def avatar(name, human=(), skeleton=(), tos=()):
    out = blank(tree_of(AVATAR))
    out["m_TOS"] = [(zlib.crc32(path.encode()), path) for path in tos]
    out["m_Name"] = name
    tree = tree_of(AVATAR)
    human_type = next(node for node in tree.traverse() if node.m_Type == "HumanBone")
    skeleton_type = next(node for node in tree.traverse() if node.m_Type == "SkeletonBone")
    out["m_HumanDescription"]["m_Human"] = [
        {**blank(human_type), "m_BoneName": bone, "m_HumanName": human_name}
        for bone, human_name in human
    ]
    out["m_HumanDescription"]["m_Skeleton"] = [
        {**blank(skeleton_type), "m_Name": bone, "m_ParentName": parent}
        for bone, parent in skeleton
    ]
    return out


def clip(name, bindings=(), version=UNITY, **curves):
    """`bindings` are (path, class), and `curves` the paths of each list of curves. All else has
    something in it too, which must not be taken for a path."""
    out = filled(tree_of(ANIMATION_CLIP, version))
    out["m_Name"] = name
    binding = out["m_ClipBindingConstant"]["genericBindings"][0]
    kind = "typeID" if "typeID" in binding else "classID"
    out["m_ClipBindingConstant"]["genericBindings"] = [
        {**binding, "path": zlib.crc32(path.encode()), kind: class_id} for path, class_id in bindings
    ]
    for field, key in unity_assets.TRANSFORM_CURVES.items():
        if field in out:
            out[field] = [{**out[field][0], key: path} for path in curves.get(field, ())]
    return out


def mesh(count):
    """With a bind pose for each bone, which only moves it along X."""
    out = blank(tree_of(MESH))
    for bone in range(count):
        pose = {f"e{row}{column}": float(row == column) for row in range(4) for column in range(4)}
        out["m_BindPose"].append({**pose, "e03": -float(bone)})
        out["m_BoneNameHashes"].append(0xF0000000 + bone)
    # These come after what is read.
    out["m_IndexBuffer"] = [0, 0, 1, 0, 2, 0]
    return out


def encode(class_id, value):
    if isinstance(value, bytes):
        return value
    writer = EndianBinaryWriter(endian="<")
    TypeTreeHelper.write_typetree(value, tree_of(class_id), writer)
    return writer.bytes


def serialized(objects, version=UNITY, typetrees=True, externals=(), stripped=()):
    """A file of format 22. `objects` are (path ID, class, value), and the path IDs in `stripped`
    get a type that is marked so."""
    types, table, data = [], EndianBinaryWriter(endian="<"), b""
    rows = []
    for path_id, class_id, value in objects:
        key = (class_id, path_id in stripped)
        if key not in types:
            types.append(key)
        raw = encode(class_id, value)
        data += b"\0" * (-len(data) % 8)
        rows.append((path_id, len(data), len(raw), types.index(key)))
        data += raw
    meta = EndianBinaryWriter(endian="<")
    meta.write_string_to_null(version)
    meta.write_int(WINDOWS)
    meta.write_boolean(typetrees)
    meta.write_int(len(types))
    for class_id, is_stripped in types:
        meta.write_int(class_id)
        meta.write_boolean(is_stripped)
        meta.write_short(-1)
        meta.write_bytes(bytes(16))
        if typetrees:
            tree_of(class_id).dump_blob(meta, 22)
            meta.write_int(0)
    meta.write_int(len(rows))
    for path_id, start, size, type_id in rows:
        # The header has 48 bytes, so alignment in here is that of the file.
        meta.align_stream(4)
        meta.write_long(path_id)
        meta.write_long(start)
        meta.write_u_int(size)
        meta.write_int(type_id)
    meta.write_int(0)
    meta.write_int(len(externals))
    for path in externals:
        meta.write_string_to_null("")
        meta.write_bytes(bytes(16))
        meta.write_int(0)
        meta.write_string_to_null(path)
    meta.write_int(0)
    meta.write_string_to_null("")
    body = meta.bytes
    start = (48 + len(body) + 15) // 16 * 16
    header = struct.pack(">4I", 0, 0, 22, 0) + b"\0\0\0\0"
    header += struct.pack(">Iqqq", len(body), start + len(data), start, 0)
    return header + body + bytes(start - 48 - len(body)) + data


def bundle(files, engine=UNITY, packer="lz4", flags=None):
    """A UnityFS archive of format 6 with one block. `files` are (name, bytes)."""
    content = b"".join(data for _, data in files)
    if packer == "lz4":
        packed, method = lz4.block.compress(content, store_size=False), 3
    elif packer == "lzma":
        filters = [{"id": lzma.FILTER_LZMA1, "dict_size": 1 << 20, "lc": 3, "lp": 0, "pb": 2}]
        packed = struct.pack("<BI", 93, 1 << 20) + lzma.compress(content, lzma.FORMAT_RAW, filters=filters)
        method = 1
    else:
        packed, method = content, 0
    info = bytes(16) + struct.pack(">iIIH", 1, len(content), len(packed), method)
    info += struct.pack(">i", len(files))
    offset = 0
    for name, data in files:
        kind = (0 if "." in name else 4) if flags is None else flags
        info += struct.pack(">qqI", offset, len(data), kind) + name.encode() + b"\0"
        offset += len(data)
    head = b"UnityFS\0" + struct.pack(">I", 6) + b"5.x.x\0" + engine.encode() + b"\0"
    size = len(head) + 20 + len(info) + len(packed)
    return head + struct.pack(">qIII", size, len(info), len(info), 0x40) + info + packed


def fixtures():
    # Siblings are in another order than their path IDs, two have one name, and the second root
    # is an inactive template as prefabs have them.
    rig = serialized(
        [
            (1, GAME_OBJECT, game_object("Hero", [11])),
            (2, GAME_OBJECT, game_object("Bone", [12])),
            (3, GAME_OBJECT, game_object("Bone", [13])),
            (4, GAME_OBJECT, game_object("Head", [14])),
            (5, GAME_OBJECT, game_object("Template", [15], active=False)),
            (6, GAME_OBJECT, game_object("Muzzle", [16])),
            (11, TRANSFORM, transform(1, children=[13, 14, 12])),
            (12, TRANSFORM, transform(2, 11, position=(1, 2, 3))),
            (13, TRANSFORM, transform(3, 11, rotation=(0, 0.5**0.5, 0, 0.5**0.5), scale=(2, 2, 2))),
            (14, TRANSFORM, transform(4, 11, position=(0, 1.5, 0))),
            (15, TRANSFORM, transform(5, children=[16])),
            (16, TRANSFORM, transform(6, 15, position=(0, 0, 0.25))),
        ],
        version="0.0.0",
    )
    yield "rig.bundle", bundle([("CAB-rig", rig), ("CAB-rig.resS", b"pixels")])

    # Parents that are missing, in another file, stripped, or of another class.
    yield (
        "stripped.assets",
        serialized(
            [
                (1, GAME_OBJECT, game_object("Orphan", [11])),
                (2, GAME_OBJECT, game_object("Attached", [12])),
                (3, GAME_OBJECT, game_object("UnderStripped", [13])),
                (4, GAME_OBJECT, game_object("Odd", [14])),
                (11, TRANSFORM, transform(1, 99)),
                (12, TRANSFORM, transform(2, ptr(7, 1), children=[ptr(8, 1)])),
                (13, TRANSFORM, transform(3, 20)),
                (14, TRANSFORM, transform(4, 30, children=[98])),
                (15, TRANSFORM, transform(97)),
                (20, TRANSFORM, bytes(12)),
                (30, MATERIAL, bytes(8)),
            ],
            typetrees=False,
            externals=["archive:/CAB-base/CAB-base"],
            stripped=[20],
        ),
    )

    # A reference from one file of a bundle to another, and a file that is cut off.
    base = serialized([(1, GAME_OBJECT, game_object("Base", [7])), (7, TRANSFORM, transform(1))])
    arm = serialized(
        [(1, GAME_OBJECT, game_object("Arm", [7])), (7, TRANSFORM, transform(1, ptr(7, 1)))],
        externals=["archive:/CAB-base/CAB-base"],
    )
    yield "partial.bundle", bundle([("CAB-arm", arm), ("CAB-base", base), ("CAB-cut", base[:300])], packer="lzma")

    # Parents and children that do not agree, and a loop.
    yield (
        "conflict.assets",
        serialized(
            [
                (11, TRANSFORM, transform(0, 12, children=[12])),
                (12, TRANSFORM, transform(0, 11, children=[11])),
                (13, TRANSFORM, transform(0, children=[14, 14])),
                (14, TRANSFORM, transform(0, 15)),
                (15, TRANSFORM, transform(0)),
            ]
        ),
    )

    # Renderers with one mesh: 21 and 22 have the same bones, 23 has them in another order, and 24
    # has one less than the mesh. 25 has bones that are null, missing, of another class, and in
    # another file. Two bones have one name.
    yield (
        "skinned.assets",
        serialized(
            [
                (1, GAME_OBJECT, game_object("Hips", [11])),
                (2, GAME_OBJECT, game_object("Arm", [12])),
                (3, GAME_OBJECT, game_object("Arm", [13])),
                *((4 + n, GAME_OBJECT, game_object(f"Body{n}", [14 + n, 21 + n])) for n in range(6)),
                (11, TRANSFORM, transform(1, children=[12, 13])),
                (12, TRANSFORM, transform(2, 11)),
                (13, TRANSFORM, transform(3, 11)),
                *((14 + n, TRANSFORM, transform(4 + n)) for n in range(6)),
                (21, SKINNED_MESH_RENDERER, renderer(4, 31, [11, 12, 13], 11)),
                (22, SKINNED_MESH_RENDERER, renderer(5, 31, [11, 12, 13], 11)),
                (23, SKINNED_MESH_RENDERER, renderer(6, 31, [11, 13, 12], 11)),
                (24, SKINNED_MESH_RENDERER, renderer(7, 31, [11, 12], 11)),
                (25, SKINNED_MESH_RENDERER, renderer(8, 32, [11, 0, 99, 40, ptr(7, 1), 12])),
                (26, SKINNED_MESH_RENDERER, renderer(9, 98, [12], 40)),
                (31, MESH, mesh(3)),
                (32, MESH, mesh(6)),
                (40, MATERIAL, bytes(8)),
            ],
            typetrees=False,
            externals=["archive:/CAB-base/CAB-base"],
        ),
    )

    # Human retargeting entries, a generic Avatar, duplicate skeleton names, and a missing Avatar.
    yield (
        "avatars.assets",
        serialized(
            [
                (1, GAME_OBJECT, game_object("Rig", [11, 21, 41])),
                (2, GAME_OBJECT, game_object("Head", [12])),
                (3, GAME_OBJECT, game_object("Other", [13, 22])),
                (11, TRANSFORM, transform(1, children=[12])),
                (12, TRANSFORM, transform(2, 11)),
                (13, TRANSFORM, transform(3)),
                (21, ANIMATOR, animator(1, 31)),
                (22, ANIMATOR, animator(3, 99)),
                (31, AVATAR, avatar("Human", [("Head", "Head")], [("Head", "Rig")])),
                (32, AVATAR, avatar("Generic")),
                (41, SKINNED_MESH_RENDERER, renderer(1, 42, [11, 12], 11)),
                (42, MESH, mesh(2)),
            ],
            typetrees=False,
        ),
    )


    # Both hands have one name and different paths, and both fingers have one path. 18 is not below an
    # Animator. The second clip has its paths as text, and the last is cut off.
    yield (
        "clips.assets",
        serialized(
            [
                (1, GAME_OBJECT, game_object("Hero", [11, 21])),
                (2, GAME_OBJECT, game_object("LeftArm", [12])),
                (3, GAME_OBJECT, game_object("RightArm", [13])),
                (4, GAME_OBJECT, game_object("Hand", [14])),
                (5, GAME_OBJECT, game_object("Hand", [15])),
                (6, GAME_OBJECT, game_object("Finger", [16])),
                (7, GAME_OBJECT, game_object("Finger", [17])),
                (8, GAME_OBJECT, game_object("Loose", [18])),
                (11, TRANSFORM, transform(1, children=[12, 13])),
                (12, TRANSFORM, transform(2, 11, children=[14])),
                (13, TRANSFORM, transform(3, 11, children=[15])),
                (14, TRANSFORM, transform(4, 12, children=[16, 17])),
                (15, TRANSFORM, transform(5, 13)),
                (16, TRANSFORM, transform(6, 14)),
                (17, TRANSFORM, transform(7, 14)),
                (18, TRANSFORM, transform(8)),
                (21, ANIMATOR, animator(1, 31)),
                (31, AVATAR, avatar("Generic")),
                (
                    51,
                    ANIMATION_CLIP,
                    clip(
                        "Wave",
                        [
                            ("LeftArm/Hand", TRANSFORM),
                            ("LeftArm/Hand", SKINNED_MESH_RENDERER),
                            ("LeftArm/Hand", TRANSFORM),
                            ("RightArm/Hand", TRANSFORM),
                            ("LeftArm/Hand/Finger", TRANSFORM),
                            ("", ANIMATOR),
                            ("Hand", TRANSFORM),
                            ("Loose", TRANSFORM),
                        ],
                    ),
                ),
                (
                    52,
                    ANIMATION_CLIP,
                    clip(
                        "Legacy",
                        m_RotationCurves=["LeftArm"],
                        m_CompressedRotationCurves=["RightArm"],
                        m_EulerCurves=["LeftArm"],
                        m_PositionCurves=["RightArm/Hand"],
                        m_ScaleCurves=["Gone"],
                    ),
                ),
                (53, ANIMATION_CLIP, bytes(6)),
            ],
            typetrees=False,
        ),
    )

    # A clip without the hierarchy it is for. Only the Avatar knows the text of a path.
    yield (
        "clip_only.assets",
        serialized(
            [
                (31, AVATAR, avatar("Human", tos=["Hips", "Hips/Spine"])),
                (51, ANIMATION_CLIP, clip("Idle", [("Hips/Spine", TRANSFORM), ("Hips/Tail", TRANSFORM)])),
            ]
        ),
    )


def check_clip_layouts():
    """Every layout of a clip, against what UnityPy reads of it as a whole."""
    for version in ("5.0.0f4", "5.3.0f4", "5.6.0f3", "2018.4.0f1", "2022.1.0f1", UNITY, "6000.0.1f1", "6000.5.0f1"):
        for endian in "<>":
            node = tree_of(ANIMATION_CLIP, version)
            value = clip("Any", [("A/B", TRANSFORM), ("C", ANIMATOR)], version, m_RotationCurves=["A/B", "D"])
            writer = EndianBinaryWriter(endian=endian)
            TypeTreeHelper.write_typetree(value, node, writer)
            data = writer.bytes
            whole = TypeTreeHelper.read_typetree(
                node, EndianBinaryReader(data, endian), byte_size=len(data), check_read=True
            )
            assert whole["m_ClipBindingConstant"]["genericBindings"][1]["path"] == zlib.crc32(b"C"), version
            found = unity_assets.clip(unity_assets.ClipReader(EndianBinaryReader(data, endian)).read(node))
            expected = [("A/B", [TRANSFORM], "A/B"), ("D", [TRANSFORM], "D"), ("C", [ANIMATOR], None)]
            expected = [[zlib.crc32(path.encode()), *rest] for path, *rest in expected]
            assert found == {"name": "Any", "paths": expected}, (version, endian, found)


def error_cases():
    plain = serialized([(1, GAME_OBJECT, game_object("A"))])
    yield "not_unity", b"no such file" * 40
    yield "not_unity", b""
    yield "unsupported", b"UnityArchive\0" + bytes(200)
    yield "unsupported", bundle([("CAB-a.resS", b"x")])
    yield "version_missing", bundle([("CAB-a", plain)], engine="0.0.0")
    yield "malformed", bundle([("CAB-a", plain[:250])])
    yield "malformed", serialized([(1, GAME_OBJECT, game_object("A")), (1, GAME_OBJECT, game_object("B"))])
    whole = bundle([("CAB-a", plain)])
    yield "malformed", whole[: len(whole) // 2]
    # An object table that says it has 2^31-1 entries.
    empty = bytearray(serialized([], typetrees=False))
    # Version, platform, TypeTree flag, and type count come before the objects.
    at = 48 + len(UNITY) + 1 + 4 + 1 + 4
    empty[at : at + 4] = struct.pack("<i", 2**31 - 1)
    yield "limit", bytes(empty) + bytes(128)
    # A block that says it unpacks to 4 GiB.
    large = bytearray(whole)
    info = whole.index(b"2022.3.10f1\0") + 12 + 20
    large[info + 20 : info + 24] = b"\xff\xff\xff\xff"
    yield "limit", bytes(large)


def run(data):
    with tempfile.TemporaryDirectory() as folder:
        source, target = os.path.join(folder, "input"), os.path.join(folder, "out.json")
        with open(source, "wb") as file:
            file.write(data)
        script = os.path.join(TOOL, "unity_assets.py")
        done = subprocess.run(
            [sys.executable, "-I", "-B", script, source, target], capture_output=True, cwd=folder, timeout=120
        )
        if done.returncode or done.stdout or done.stderr:
            raise SystemExit(f"unity_assets.py failed: {done.returncode} {done.stdout} {done.stderr}")
        with open(target, "rb") as file:
            return file.read()


def compare(name, data):
    path = os.path.join(FIXTURES, name)
    if WRITE:
        with open(path, "wb") as file:
            file.write(data)
        return
    with open(path, "rb") as file:
        if file.read() != data:
            raise SystemExit(f"{name} is not what is committed; see --write")


def main():
    check_clip_layouts()
    for name, data in fixtures():
        out = run(data)
        assert out == run(data), name
        assert "result" in json.loads(out), out
        compare(name, data)
        compare(f"{name}.json", out + b"\n")
    for index, (code, data) in enumerate(error_cases()):
        out = json.loads(run(data))
        assert out.get("error", {}).get("code") == code, (index, code, out)
    # No damage may end in anything but a result or an error.
    chance = random.Random(11)
    for name, data in fixtures():
        for _ in range(10):
            broken = bytearray(data)
            for _ in range(chance.randint(1, 4)):
                broken[chance.randrange(len(broken))] = chance.choice([0, 1, 127, 128, 255])
            json.loads(run(bytes(broken)))
    print("unity_assets.py: ok")


if __name__ == "__main__":
    main()
