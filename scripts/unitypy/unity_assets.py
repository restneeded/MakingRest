"""Reads the GameObjects, Transforms, SkinnedMeshRenderers, and the bones of Meshes of a Unity bundle
or serialized file with UnityPy.

    python.exe -I -B unity_assets.py <input> <output.json>

build-unitypy.ps1 puts this next to an embedded Python and `lib`, which has the pinned UnityPy and
the packages it needs. makingrest-wb runs it in a process of its own, and crates/makingrest-dump/
src/unity_assets.rs reads what it writes. The same input always gives the same bytes.

The output is {"schema", "decoder", "result"} or {"schema", "decoder", "error": {"code", "message"}}.
Both exit with 0. Any other exit is a fault of this program.

UnityPy trusts the counts and sizes in a file. They are bounded here, where it uses them, since an
input can be anything.
"""

import hashlib
import json
import lzma
import math
import os
import struct
import sys
import types

SCHEMA = 1
UNITYPY = "a1144d091088ccdb3f137c7071b9664735c8fbad"

MAX_INPUT = 64 * 1024 * 1024
# All that is decompressed of one bundle.
MAX_UNPACKED = 256 * 1024 * 1024
MAX_LZMA_DICTIONARY = 128 * 1024 * 1024
MAX_OUTPUT = 256 * 1024 * 1024
# Of one list in a file, such as its objects, types, or blocks.
MAX_COUNT = 500_000
MAX_FILES = 4096
# Nodes of all TypeTrees, also those that are visited more than once.
MAX_TREE_NODES = 2_000_000
MAX_OBJECT = 16 * 1024 * 1024
# Objects that are read. The registry takes no more nodes than this, and a renderer can make two.
MAX_DECODED = 250_000
MAX_TEXT = 1000

# Unity 5.0 is the first release with 15. Before 12, TypeTrees are not stored as blobs.
OLDEST_FORMAT = 12
NEWEST_FORMAT = 26

GAME_OBJECT = 1
TRANSFORM = 4
MESH = 43
AVATAR = 90
ANIMATOR = 95
SKINNED_MESH_RENDERER = 137
RECT_TRANSFORM = 224

# ArchiveNodeFlags of Unity.
NODE_IS_SERIALIZED_FILE = 4


class Fail(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code
        self.message = message


def malformed(message):
    return Fail("malformed", message)


def unsupported(message):
    return Fail("unsupported", message)


def limit(message):
    return Fail("limit", message)


def failure(error):
    """What went wrong, without text of the file, which can be anything."""
    if isinstance(error, Fail):
        return error
    if isinstance(error, NotImplementedError):
        return unsupported("UnityPy does not support this kind of file")
    if isinstance(error, MemoryError):
        return limit("the file needs too much memory")
    if isinstance(error, struct.error):
        return malformed("the data is cut off")
    return malformed(f"UnityPy could not read it ({type(error).__name__})")


class Budget:
    def __init__(self, size, what):
        self.left = size
        self.size = size
        self.what = what

    def take(self, count):
        self.left -= count
        if self.left < 0:
            raise limit(f"there are more than {self.size} {self.what}")


unpacked = Budget(MAX_UNPACKED, "bytes of unpacked data")
tree_nodes = Budget(MAX_TREE_NODES, "TypeTree nodes")
decoded = Budget(MAX_DECODED, "GameObjects, Transforms, renderers, and Meshes")


def load_unitypy():
    """Imports only the parts that decode. The package itself would also load its exporters, with
    image and audio libraries that are not shipped."""
    lib = os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib")
    sys.path.append(lib)
    package = types.ModuleType("UnityPy")
    package.__path__ = [os.path.join(lib, "UnityPy")]
    sys.modules["UnityPy"] = package
    exporters = types.ModuleType("UnityPy.classes.legacy_patch")
    exporters.__path__ = []
    exporters.__all__ = [
        "AudioClip",
        "GameObject",
        "Mesh",
        "Renderer",
        "Shader",
        "Sprite",
        "Texture2D",
        "Texture2DArray",
    ]
    for name in exporters.__all__:
        setattr(exporters, name, type(name, (), {}))
    sys.modules[exporters.__name__] = exporters
    import UnityPy.files  # noqa: F401  (has to be the first one)


load_unitypy()

from UnityPy.files import BundleFile as _BundleFile  # noqa: E402
from UnityPy.files import ObjectReader as _ObjectReader  # noqa: E402
from UnityPy.files import SerializedFile as _SerializedFile  # noqa: E402
from UnityPy.enums import ClassIDType, FileType  # noqa: E402
from UnityPy.helpers import CompressionHelper, ImportHelper, TypeTreeHelper  # noqa: E402
from UnityPy.helpers.TypeTreeNode import TypeTreeNode  # noqa: E402
from UnityPy.helpers.UnityVersion import UnityVersion  # noqa: E402
from UnityPy.streams import EndianBinaryReader  # noqa: E402

# UnityPy.files has the classes under the names of their modules.
bundle_module = sys.modules[_BundleFile.__module__]
serialized_module = sys.modules[_SerializedFile.__module__]
tree_module = sys.modules[TypeTreeNode.__module__]


# Bounds.


def bounded_range(count):
    """In place of `range` where UnityPy only uses it with a count from the file."""
    if count < 0:
        raise malformed("a list has a negative length")
    if count > MAX_COUNT:
        raise limit(f"a list has more than {MAX_COUNT} entries")
    return range(count)


def bounded_lzma(data, read_decompressed_size=False):
    data = bytes(data)
    if len(data) < 13:
        raise malformed("LZMA data is cut off")
    properties, dictionary = struct.unpack("<BI", data[:5])
    if dictionary > MAX_LZMA_DICTIONARY:
        raise limit("LZMA data has too large a dictionary")
    rest, lc = divmod(properties, 9)
    pb, lp = divmod(rest, 5)
    decoder = lzma.LZMADecompressor(
        format=lzma.FORMAT_RAW,
        filters=[{"id": lzma.FILTER_LZMA1, "dict_size": dictionary, "lc": lc, "lp": lp, "pb": pb}],
    )
    out = decoder.decompress(data[13 if read_decompressed_size else 5 :], max_length=unpacked.left + 1)
    if read_decompressed_size:
        # Nothing else counts these.
        unpacked.take(len(out))
    elif len(out) > unpacked.left:
        unpacked.take(len(out))
    return out


def no_decryptor(*_):
    raise unsupported("the bundle is encrypted")


parse_blob = TypeTreeNode.parse_blob.__func__
traverse = TypeTreeNode.traverse


def bounded_parse_blob(cls, reader, version):
    start = reader.Position
    count, strings = reader.read_int(), reader.read_int()
    size = tree_module._get_blob_node_struct(reader.endian, version)[0].size
    if count <= 0 or strings < 0 or count * size + strings > reader.Length - reader.Position:
        raise malformed("a TypeTree does not fit into the file")
    tree_nodes.take(count)
    reader.Position = start
    return parse_blob(cls, reader, version)


def bounded_traverse(self, *args, **kwargs):
    for node in traverse(self, *args, **kwargs):
        tree_nodes.take(1)
        yield node


for module in (bundle_module, serialized_module, tree_module):
    module.range = bounded_range
CompressionHelper.decompress_lzma = bounded_lzma
bundle_module.ArchiveStorageManager.ArchiveStorageDecryptor = no_decryptor
TypeTreeNode.parse_blob = classmethod(bounded_parse_blob)
TypeTreeNode.traverse = bounded_traverse
# A file reads its AssetBundle object when it is opened. That one is not needed here.
_ObjectReader.parse_as_object = lambda *_args, **_kwargs: []


class Bundle(_BundleFile):
    """A bundle that only lists its files, so that a bad one does not hide the others."""

    def parse_version(self):
        try:
            version = UnityVersion.from_str(self.version_engine)
        except ValueError:
            version = None
        if version is None or version.major == 0:
            raise Fail("version_missing", "the bundle does not say which version of Unity made it")
        return version

    def decompress_data(self, compressed_data, uncompressed_size, flags, index=0):
        if uncompressed_size > unpacked.left:
            unpacked.take(uncompressed_size)
        data = super().decompress_data(compressed_data, uncompressed_size, flags, index)
        if len(data) != uncompressed_size:
            raise malformed("a block of the bundle has another size than it says")
        unpacked.take(len(data))
        return data

    def read_files(self, reader, files):
        if len(files) > MAX_FILES:
            raise limit(f"the bundle has more than {MAX_FILES} files")
        self.entries = []
        # Files can overlap, which would give more data than was unpacked.
        total = Budget(MAX_UNPACKED, "bytes in the files of the bundle")
        for entry in files:
            if entry.offset < 0 or entry.size < 0 or entry.offset + entry.size > reader.Length:
                data = None
            else:
                total.take(entry.size)
                reader.Position = entry.offset
                data = bytes(reader.read(entry.size))
            self.entries.append((entry.path, getattr(entry, "flags", 0), data))


class Serialized(_SerializedFile):
    def __init__(self, *args, **kwargs):
        self.version_source = "none"
        super().__init__(*args, **kwargs)

    def set_version(self, string_version):
        """Without a version, only TypeTrees in the file can be used. None is guessed."""
        self.unity_version = string_version
        self.version = None
        sources = [("file", string_version)]
        if self.parent is not None:
            sources.append(("bundle", self.parent.version_engine))
        for source, text in sources:
            try:
                version = UnityVersion.from_str(text)
            except ValueError:
                continue
            if version.major > 0:
                self.version, self.version_source = version, source
                return


# Values.


def text(value):
    """A string that JSON and the registry take, and what had to be changed for that."""
    raw = value.encode("utf-8", "surrogateescape")
    note = None
    try:
        out = raw.decode("utf-8")
    except UnicodeDecodeError:
        out, note = raw.decode("utf-8", "replace"), "invalid_utf8"
    if len(out.encode("utf-8")) > MAX_TEXT:
        out, note = out.encode("utf-8")[:MAX_TEXT].decode("utf-8", "ignore"), "truncated"
    return out, note


def plain(value):
    return text(value)[0]


def version_text(version):
    if version is None:
        return None
    return plain(
        f"{version.major}.{version.minor}.{version.build}{version.type_str}{version.type_number}{version.postfix}"
    )


def pointer(value):
    return [value["m_FileID"], value["m_PathID"]]


def numbers(value, names):
    out = [value[name] for name in names]
    return out if all(math.isfinite(number) for number in out) else None


def check_tree(root):
    """Fails for a TypeTree with a part that takes no data, since any number of those would fit
    into an object."""
    least = {}

    def visit(node):
        if id(node) in least:
            return least[id(node)]
        children = node.m_Children
        if node.m_Type in TypeTreeHelper.FUNCTION_READ_MAP:
            size = 1
        elif children and children[0].m_Type == "Array":
            if len(children[0].m_Children) != 2:
                raise malformed("a TypeTree has an array without a type")
            visit(children[0].m_Children[1])
            size = 4
        else:
            size = sum(visit(child) for child in children)
        if size == 0:
            raise malformed("a TypeTree has a part without data")
        least[id(node)] = size
        return size

    visit(root)


# Files.


def game_object(tree):
    name, note = text(tree["m_Name"])
    return {
        "name": name,
        "name_note": note,
        "active": bool(tree["m_IsActive"]),
        "layer": tree["m_Layer"],
        "tag": tree["m_Tag"],
        "components": len(tree["m_Component"]),
    }


def transform(tree):
    return {
        "game_object": pointer(tree["m_GameObject"]),
        "father": pointer(tree["m_Father"]),
        "children": [pointer(child) for child in tree["m_Children"]],
        "position": numbers(tree["m_LocalPosition"], "xyz"),
        "rotation": numbers(tree["m_LocalRotation"], "xyzw"),
        "scale": numbers(tree["m_LocalScale"], "xyz"),
    }


def renderer(tree):
    """`bones` has every place of m_Bones, also those with a null pointer."""
    return {
        "game_object": pointer(tree["m_GameObject"]),
        "mesh": pointer(tree["m_Mesh"]),
        "root_bone": pointer(tree["m_RootBone"]),
        "bones": [pointer(bone) for bone in tree["m_Bones"]],
    }


def avatar(tree):
    """The retargeting description, not the large runtime skeleton poses."""
    description = tree["m_HumanDescription"]
    return {
        "name": plain(tree["m_Name"]),
        "tos": [[first, plain(second)] for first, second in tree["m_TOS"]],
        "human": [
            {"bone_name": plain(bone["m_BoneName"]), "human_name": plain(bone["m_HumanName"])}
            for bone in description["m_Human"]
        ],
        "skeleton": [
            {"name": plain(bone["m_Name"]), "parent_name": plain(bone["m_ParentName"])}
            for bone in description["m_Skeleton"]
        ],
        "root_motion_bone_name": plain(description["m_RootMotionBoneName"]),
    }


def animator(tree):
    return {"game_object": pointer(tree["m_GameObject"]), "avatar": pointer(tree["m_Avatar"])}


MATRIX = [f"e{row}{column}" for row in range(4) for column in range(4)]


def mesh(tree):
    """A matrix has its rows one after the other, and is null if a number of it is not finite."""
    return {
        "bind_poses": [numbers(pose, MATRIX) for pose in tree["m_BindPose"]],
        "bone_name_hashes": list(tree["m_BoneNameHashes"]),
    }


# The list of the output that a class is in, and what makes an entry of it.
CLASSES = {
    GAME_OBJECT: ("game_objects", game_object),
    TRANSFORM: ("transforms", transform),
    RECT_TRANSFORM: ("transforms", transform),
    SKINNED_MESH_RENDERER: ("renderers", renderer),
    MESH: ("meshes", mesh),
    AVATAR: ("avatars", avatar),
    ANIMATOR: ("animators", animator),
}


def read_mesh(node, reader, asset):
    """Reads up to the last field that is needed. The vertices and indices come after those, and
    UnityPy would read them byte by byte."""
    config = TypeTreeHelper.TypeTreeConfig(True, asset, False)
    needed = {"m_BindPose", "m_BoneNameHashes"}
    tree = {}
    for child in node.m_Children:
        tree[child.m_Name] = TypeTreeHelper.read_value(child, reader, config)
        if needed <= tree.keys():
            break
    return tree


def read_object(asset, item, data, checked):
    if item.byte_start < asset.header.data_offset or item.byte_start + item.byte_size > len(data):
        raise malformed("the object is not inside the file")
    if item.byte_size > MAX_OBJECT:
        raise limit(f"the object is larger than {MAX_OBJECT} bytes")
    embedded = item.serialized_type is not None and item.serialized_type.node is not None
    if not embedded and asset.version is None:
        raise Fail("version_missing", "without a TypeTree, the version of Unity has to be known")
    try:
        node = item._get_typetree_node()
    except (KeyError, ValueError, AssertionError) as error:
        raise unsupported("UnityPy has no TypeTree of this class for this version") from error
    if id(node) not in checked:
        check_tree(node)
        checked[id(node)] = node
    own = EndianBinaryReader(data[item.byte_start : item.byte_start + item.byte_size], asset.header.endian)
    if item.class_id == MESH:
        tree = read_mesh(node, own, asset)
    else:
        tree = TypeTreeHelper.read_typetree(
            node, own, as_dict=True, byte_size=item.byte_size, check_read=True, assetsfile=asset
        )
    try:
        out = CLASSES[item.class_id][1](tree)
    except (KeyError, TypeError, AttributeError) as error:
        raise malformed("the TypeTree lacks a field that this class has") from error
    out["typetree"] = "embedded" if embedded else "tpk"
    return out


def read_serialized(name, data, parent):
    if len(data) < 48:
        raise malformed("the file is cut off")
    version = struct.unpack(">I", data[8:12])[0]
    if not OLDEST_FORMAT <= version <= NEWEST_FORMAT:
        raise unsupported(
            f"serialized file format {version} is not one of {OLDEST_FORMAT} to {NEWEST_FORMAT}"
        )

    repeated = []
    from_reader = _ObjectReader.from_reader

    def one_object(asset, reader):
        item = from_reader(asset, reader)
        if version >= 16 and item.type_id < 0:
            raise malformed("an object has a negative type")
        if item.path_id in asset.objects:
            repeated.append(item.path_id)
        return item

    serialized_module.ObjectReader = types.SimpleNamespace(from_reader=one_object)
    asset = Serialized(EndianBinaryReader(data), parent, name=name)
    if repeated:
        # Nothing says which of them a reference means.
        raise malformed("two objects of the file have the same path ID")

    found = {
        "game_objects": [],
        "transforms": [],
        "renderers": [],
        "meshes": [],
        "avatars": [],
        "animators": [],
        "failed": [],
    }
    classes = {}
    checked = {}
    for path_id, item in sorted(asset.objects.items()):
        kind = ClassIDType(item.class_id).name
        classes[kind] = classes.get(kind, 0) + 1
        if item.class_id not in CLASSES:
            continue
        decoded.take(2 if item.class_id == SKINNED_MESH_RENDERER else 1)
        about = {"path_id": path_id, "class_id": item.class_id}
        about["stripped"] = bool(item.is_stripped) or bool(
            item.serialized_type is not None and item.serialized_type.is_stripped_type
        )
        try:
            about.update(read_object(asset, item, data, checked))
        except Exception as error:
            problem = failure(error)
            about.update(code=problem.code, message=problem.message)
            found["failed"].append(about)
            continue
        found[CLASSES[item.class_id][0]].append(about)

    platform = asset._m_target_platform
    about = {
        "name": plain(name),
        "sha256": hashlib.sha256(data).hexdigest(),
        "bytes": len(data),
        "format": version,
        "big_endian": asset.header.endian == ">",
        "unity_version": plain(asset.unity_version),
        "effective_version": version_text(asset.version),
        "version_source": asset.version_source,
        "platform": platform,
        "platform_name": asset.target_platform.name,
        "has_typetrees": asset._enable_type_tree,
        "objects": len(asset.objects),
        "classes": classes,
        "externals": [
            {
                "path": plain(one.path),
                "guid": bytes(one.guid).hex() if one.guid is not None else None,
                "type": one.type,
            }
            for one in asset.externals
        ],
        **found,
    }
    return about, {path_id: item.class_id for path_id, item in asset.objects.items()}


def is_resource(name):
    return name.endswith((".resS", ".resource", ".config", ".xml", ".dat"))


def read(data):
    if data.startswith(b"UnityArchive\0"):
        raise unsupported("UnityArchive files are not supported")
    kind, _ = ImportHelper.check_file_type(EndianBinaryReader(data))
    files, failed, skipped, ids = [], [], [], []

    if kind == FileType.AssetsFile:
        about, objects = read_serialized("", data, None)
        files.append(about)
        ids.append(objects)
        bundle = None
    elif kind == FileType.BundleFile:
        opened = Bundle(EndianBinaryReader(data), None, name="")
        bundle = {
            "signature": opened.signature,
            "format": opened.version,
            "player_version": plain(opened.version_player),
            "engine_version": plain(opened.version_engine),
        }
        names = set()
        first = None
        for name, flags, content in opened.entries:
            try:
                if name in names:
                    raise malformed("the bundle has another file with this name")
                names.add(name)
                if content is None:
                    raise malformed("the file is not inside the bundle")
                inner, _ = ImportHelper.check_file_type(EndianBinaryReader(content))
                if inner != FileType.AssetsFile or is_resource(name):
                    if flags & NODE_IS_SERIALIZED_FILE or "." not in name:
                        raise malformed("the file is not a serialized file that can be read")
                    skipped.append(plain(name))
                    continue
                about, objects = read_serialized(name, content, opened)
            except Exception as error:
                problem = failure(error)
                first = first or problem
                failed.append({"name": plain(name), "code": problem.code, "message": problem.message})
                continue
            files.append(about)
            ids.append(objects)
        if not files:
            raise first or unsupported("the bundle has no serialized file")
    elif kind in (FileType.WebFile, FileType.ZIP):
        raise unsupported("unpack the web data or archive, and pass one of the files in it")
    else:
        raise Fail("not_unity", "the file is not a whole Unity bundle or serialized file")

    # What a pointer can hit that is none of the objects that were read.
    wanted = set()
    for about in files:
        for one in about["transforms"]:
            for _, path_id in (one["game_object"], one["father"], *one["children"]):
                wanted.add(path_id)
        for one in about["renderers"]:
            for _, path_id in (one["game_object"], one["mesh"], one["root_bone"], *one["bones"]):
                wanted.add(path_id)
        for one in about["animators"]:
            for _, path_id in (one["game_object"], one["avatar"]):
                wanted.add(path_id)
    for about, objects in zip(files, ids):
        about["targets"] = [[path_id, objects[path_id]] for path_id in sorted(wanted & objects.keys())]
    return {"bundle": bundle, "files": files, "failed_files": failed, "skipped_files": skipped}


def main():
    source, target = sys.argv[1:]
    # UnityPy prints what it cannot read.
    sys.stdout = open(os.devnull, "w", encoding="utf-8")
    out = {"schema": SCHEMA, "decoder": f"unitypy-{UNITYPY}"}
    try:
        with open(source, "rb") as file:
            data = file.read(MAX_INPUT + 1)
        if len(data) > MAX_INPUT:
            raise limit(f"the file is larger than {MAX_INPUT} bytes")
        result = json.dumps({**out, "result": read(data)}, allow_nan=False, sort_keys=True)
        if len(result) > MAX_OUTPUT:
            raise limit(f"what the file has takes more than {MAX_OUTPUT} bytes")
    except Exception as error:
        problem = failure(error)
        out["error"] = {"code": problem.code, "message": problem.message}
        result = json.dumps(out, sort_keys=True)
    with open(target, "x", encoding="ascii", newline="\n") as file:
        file.write(result)


if __name__ == "__main__":
    main()
