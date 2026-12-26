// A module that describes itself like client.dll of a Source engine game, for the live test of
// member, interface, and console variable names. The structures have the layout of the engine, and the shapes of
// the code are those found in the client.dll of Garry's Mod.
#pragma clang diagnostic ignored "-Winvalid-offsetof"
#pragma section(".CRT$XCA", read)
#pragma section(".CRT$XCZ", read)
#define NOINLINE __attribute__((noinline))
// Called as if it were in another file, with all of its arguments.
#define HELPER __attribute__((noinline, weak))
#define EXPORT extern "C" __declspec(dllexport)
typedef decltype(sizeof(0)) size_type;
inline void *operator new(size_type, void *place) noexcept { return place; }
static void *volatile g_freed;
static volatile size_type g_freed_size;
HELPER void operator delete(void *at) noexcept { g_freed = at; }
HELPER void operator delete(void *at, size_type size) noexcept {
    g_freed = at;
    g_freed_size = size;
}
#define offset_of(type, member) __builtin_offsetof(type, member)

extern "C" int _fltused = 0;
extern "C" int _purecall() { return 0; }
extern "C" HELPER int atexit(void (*)()) { return 0; }
// MSVC RTTI descriptors point at the vftable of type_info, which the C++ runtime normally
// supplies.
extern "C" void type_info_method() {}
#ifdef _M_IX86
#define POINTER ".long _type_info_method\n"
#else
#define POINTER ".quad type_info_method\n"
#endif
__asm__(".section .rdata,\"dr\"\n"
        ".p2align 3\n"
        ".globl \"??_7type_info@@6B@\"\n"
        "\"??_7type_info@@6B@\":\n" POINTER ".text\n");
class type_info {
public:
    virtual ~type_info();
};
class RuntimeType : public type_info {
public:
    ~RuntimeType();
};
RuntimeType::~RuntimeType() {}
type_info::~type_info() {}
EXPORT RuntimeType runtime_type;
RuntimeType runtime_type;

// --- The engine's descriptions ---

struct RecvTable;
struct RecvProp {
    const char *name;
    int type;
    int flags;
    int string_size;
    bool in_array;
    const void *extra;
    RecvProp *array;
    void *length_proxy;
    void *proxy;
    void *table_proxy;
    RecvTable *table;
    int offset;
    int stride;
    int elements;
    const char *parent;
    // Sets them one by one, so that what a helper sets again is stored only once.
    explicit RecvProp(int kind)
        : name(0), type(kind), flags(0), string_size(0), in_array(false), extra(0), array(0),
          length_proxy(0), proxy(0), table_proxy(0), table(0), offset(0), stride(-1), elements(1),
          parent(0) {}
};
struct RecvTable {
    RecvProp *props;
    int count;
    void *decoder;
    const char *name;
    bool initialized;
    HELPER void Construct(RecvProp *all, int number, const char *called);
};
void RecvTable::Construct(RecvProp *all, int number, const char *called) {
    props = all;
    count = number;
    decoder = 0;
    name = called;
    initialized = false;
}
struct ClientClass {
    void *create;
    void *create_event;
    const char *name;
    RecvTable *table;
    ClientClass *next;
    int id;
};
struct datamap_t;
struct typedescription_t {
    int type;
    const char *name;
    int offset[2];
    unsigned short count;
    short flags;
    const char *external;
    void *operations;
    void *input;
    datamap_t *inner;
    int bytes;
    void *overridden;
    int override_count;
    float tolerance;
};
struct datamap_t {
    typedescription_t *items;
    int count;
    const char *class_name;
    datamap_t *base;
};

typedef void (*TableProxy)(const RecvProp *, void **, void *, int);
NOINLINE void SameObject(const RecvProp *, void **out, void *data, int) { *out = data; }
static void *g_rules;
NOINLINE void OtherObject(const RecvProp *, void **out, void *, int) { *out = g_rules; }

NOINLINE void ReadInt() { g_rules = &g_rules; }

HELPER RecvProp RecvPropInt(const char *name, int offset, int size, int flags, void *proxy) {
    RecvProp out(0);
    if (!proxy) proxy = size == 1 ? (void *)&g_rules : (void *)&ReadInt;
    out.name = name;
    out.offset = offset;
    out.flags = flags;
    out.proxy = proxy;
    return out;
}
HELPER RecvProp RecvPropFloat(const char *name, int offset, int size, int flags, void *proxy) {
    RecvProp out(1);
    out.name = name;
    out.offset = offset;
    out.flags = flags;
    out.string_size = size;
    out.proxy = proxy;
    return out;
}
// Its size only matters to an assertion, so the released engine never reads it.
HELPER RecvProp RecvPropVector(const char *name, int offset, int, int flags, void *proxy) {
    RecvProp out(2);
    out.name = name;
    out.offset = offset;
    out.flags = flags;
    out.proxy = proxy;
    return out;
}
HELPER RecvProp RecvPropDataTable(const char *name, int offset, int flags, RecvTable *table,
                                    TableProxy proxy) {
    RecvProp out(6);
    out.name = name;
    out.offset = offset;
    out.flags = flags;
    out.table = table;
    out.table_proxy = (void *)proxy;
    return out;
}
static RecvTable g_arrays[4];
static volatile int g_array;
HELPER RecvProp RecvPropArray3(const char *name, int offset, int size, int elements, RecvProp one,
                                 TableProxy proxy) {
    RecvTable *table = &g_arrays[g_array++ & 3];
    table->name = one.name;
    table->count = elements;
    table->decoder = (void *)(size_type)size;
    RecvProp out(6);
    out.name = name;
    out.offset = offset;
    out.table = table;
    out.table_proxy = (void *)proxy;
    return out;
}

#define TABLE(name)                                                                                \
    RecvTable name;                                                                                \
    alignas(16) static char name##_space[16 * sizeof(RecvProp)];                                   \
    NOINLINE void Init_##name() {                                                                  \
        RecvProp *const name##_props = (RecvProp *)name##_space;                                    \
        RecvProp *next = name##_props;                                                             \
        new (next++) RecvProp(RecvPropInt("should_never_see_this", 0, 4, 0, 0));
#define END_TABLE(name)                                                                            \
    name.Construct(name##_props + 1, (int)(next - name##_props) - 1, #name);                       \
    }
#define MEMBER(type, member) #member, offset_of(type, member), sizeof(((type *)0)->member), 0, 0

// --- The game's classes ---

struct Vector {
    float x, y, z;
};
struct Local {
    int m_iHideHUD;
    float m_flFallVelocity;
};
struct Shared {
    float m_flCharge;
    int m_nMode;
};
// Only the name of a function that takes a pointer to it tells of this type, and not its size.
// The iterators of a static C++ runtime are like that. As it copies itself, methods use the
// argument where it is.
struct Offer {
    Offer(const Offer &other) : price(other.price), item(other.item) {}
    int price;
    int item;
};
volatile float g_out;
volatile int g_count;

class C_Entity {
public:
    virtual ClientClass *GetClientClass();
    virtual datamap_t *GetPredDescMap();
    virtual int Damage(int amount);
    virtual void Think(float time);
    virtual int Trade(int count, Offer offer, int *left);
    int m_unnamed;
    int m_iHealth;
    float m_flSpeed;
    Vector m_vecOrigin;
    bool m_bAlive;
};
class C_Player : public C_Entity {
public:
    ClientClass *GetClientClass() override;
    datamap_t *GetPredDescMap() override;
    int Damage(int amount) override;
    void Think(float time) override;
    int m_iAmmo[8];
    Local m_Local;
    Shared m_Shared;
    unsigned m_hWeapon;
};
// Its table leads to the members of another object.
class C_RulesProxy : public C_Entity {
public:
    ClientClass *GetClientClass() override;
    int Damage(int amount) override;
    int m_state;
};
// Hands out the description of a class that is not its own.
class C_Monster : public C_Entity {
public:
    datamap_t *GetPredDescMap() override;
    int Damage(int amount) override;
    int m_rage;
};

TABLE(DT_Entity)
new (next++) RecvProp(RecvPropInt(MEMBER(C_Entity, m_iHealth)));
new (next++) RecvProp(RecvPropFloat(MEMBER(C_Entity, m_flSpeed)));
new (next++) RecvProp(RecvPropVector(MEMBER(C_Entity, m_vecOrigin)));
END_TABLE(DT_Entity)

TABLE(DT_Local)
new (next++) RecvProp(RecvPropInt(MEMBER(Local, m_iHideHUD)));
new (next++) RecvProp(RecvPropFloat(MEMBER(Local, m_flFallVelocity)));
END_TABLE(DT_Local)

TABLE(DT_LocalPlayerExclusive)
new (next++) RecvProp(RecvPropDataTable("m_Local", offset_of(C_Player, m_Local), 0, &DT_Local, SameObject));
new (next++) RecvProp(RecvPropArray3("m_iAmmo", offset_of(C_Player, m_iAmmo), 4, 8,
                                     RecvPropInt("m_iAmmo[0]", offset_of(C_Player, m_iAmmo), 4, 0, 0),
                                     SameObject));
END_TABLE(DT_LocalPlayerExclusive)

TABLE(DT_Player)
new (next++) RecvProp(RecvPropDataTable("baseclass", 0, 0, &DT_Entity, SameObject));
new (next++) RecvProp(RecvPropDataTable("localdata", 0, 0, &DT_LocalPlayerExclusive, SameObject));
END_TABLE(DT_Player)

TABLE(DT_Rules)
new (next++) RecvProp(RecvPropInt("m_iRound", offset_of(C_RulesProxy, m_state), 4, 0, 0));
END_TABLE(DT_Rules)

TABLE(DT_RulesProxy)
new (next++) RecvProp(RecvPropDataTable("rules_data", 0, 0, &DT_Rules, OtherObject));
END_TABLE(DT_RulesProxy)

ClientClass g_entity_class = {0, 0, "CEntity", &DT_Entity, 0, 1};
ClientClass g_player_class = {0, 0, "CPlayer", &DT_Player, 0, 2};
ClientClass g_rules_class = {0, 0, "CRulesProxy", &DT_RulesProxy, 0, 3};

datamap_t g_entity_map = {0, 0, "C_Entity", 0};
datamap_t g_player_map = {0, 0, "C_Player", &g_entity_map};
datamap_t g_shared_map = {0, 0, "Shared", 0};
datamap_t g_monster_map = {0, 0, "C_OldMonster", &g_entity_map};
#define FIELD(type, member, kind, inner)                                                           \
    {kind, #member, {(int)offset_of(type, member), 0}, 1, 0x100, 0, 0, 0, inner,                   \
     sizeof(((type *)0)->member), 0, 0, 0}
static typedescription_t g_entity_items[] = {
    {}, FIELD(C_Entity, m_iHealth, 5, 0), FIELD(C_Entity, m_bAlive, 6, 0)};
static typedescription_t g_player_items[] = {
    {}, FIELD(C_Player, m_Shared, 10, &g_shared_map), FIELD(C_Player, m_hWeapon, 13, 0)};
static typedescription_t g_shared_items[] = {
    {}, FIELD(Shared, m_flCharge, 1, 0), FIELD(Shared, m_nMode, 5, 0)};
static typedescription_t g_monster_items[] = {{}, FIELD(C_Monster, m_rage, 5, 0)};
#define DESCRIBE(map, list)                                                                        \
    NOINLINE void Describe_##map() {                                                               \
        map.count = sizeof(list) / sizeof(list[0]) - 1;                                            \
        map.items = &list[1];                                                                      \
    }
DESCRIBE(g_entity_map, g_entity_items)
DESCRIBE(g_player_map, g_player_items)
DESCRIBE(g_shared_map, g_shared_items)
DESCRIBE(g_monster_map, g_monster_items)

ClientClass *C_Entity::GetClientClass() { return &g_entity_class; }
ClientClass *C_Player::GetClientClass() { return &g_player_class; }
ClientClass *C_RulesProxy::GetClientClass() { return &g_rules_class; }
datamap_t *C_Entity::GetPredDescMap() { return &g_entity_map; }
datamap_t *C_Player::GetPredDescMap() { return &g_player_map; }
datamap_t *C_Monster::GetPredDescMap() { return &g_monster_map; }

int C_Entity::Damage(int amount) {
    if (!m_bAlive) return m_unnamed;
    m_iHealth -= amount * g_count;
    return m_iHealth;
}
void C_Entity::Think(float time) {
    g_out = m_flSpeed * time;
    m_vecOrigin.z += time;
}
__declspec(dllexport) HELPER bool IsFair(Offer *offer) { return offer->price < g_count; }
int C_Entity::Trade(int count, Offer offer, int *left) {
    if (!IsFair(&offer)) return 0;
    *left = m_iHealth - count;
    return offer.item;
}
int C_Player::Damage(int amount) {
    m_iAmmo[3] -= amount;
    m_Shared.m_nMode = g_count;
    g_count = m_hWeapon;
    return m_iHealth + m_Local.m_iHideHUD;
}
void C_Player::Think(float time) {
    m_Local.m_flFallVelocity = time * g_out;
    m_Shared.m_flCharge += time;
}
int C_RulesProxy::Damage(int amount) {
    m_state += amount * g_count;
    return m_state;
}
int C_Monster::Damage(int amount) {
    m_rage += amount - g_count;
    return m_rage;
}

EXPORT C_Entity g_entity;
C_Entity g_entity;
EXPORT C_Player g_player;
C_Player g_player;
EXPORT C_RulesProxy g_rules_proxy;
C_RulesProxy g_rules_proxy;
EXPORT C_Monster g_monster;
C_Monster g_monster;

// --- Interfaces ---

// Only the name says what an interface is, so the program calls methods by their place.
#ifdef _M_IX86
#define METHOD __thiscall
#else
#define METHOD
#endif
struct Interface {
    void *const *methods;
    template <int slot, class R, class... Args> R Call(Args... args) {
        return ((R(METHOD *)(Interface *, Args...))methods[slot])(this, args...);
    }
};
typedef void *(*Factory)(const char *name, int *result);
struct IRegistry {
    virtual void *Find(const char *name) = 0;
};
static Interface *engine;
static Interface *trace;
static Interface *surface;
static Interface *mixed;
static Interface *found;
static Interface *input;
static Interface *input_copy;
static Interface *unknown;
Interface *volatile g_fallback;
IRegistry *volatile g_registry;
struct TwoTables : Interface {
    Interface second;
};
static TwoTables *files;

EXPORT bool Connect(Factory factory) {
    engine = (Interface *)factory("VEngineClient015", 0);
    if (!engine) return false;
    trace = (Interface *)factory("EngineTraceClient003", 0);
    if (!trace) return false;
    mixed = (Interface *)factory("VModelInfoClient006", 0);
    files = (TwoTables *)factory("VFileSystem022", 0);
    surface = (Interface *)factory("VGUI_Surface030", 0);
    unknown = (Interface *)factory("VMadeUpByThisMod003", 0);
    // Not a factory, so what the name means there is unknown.
    found = (Interface *)g_registry->Find("VDebugOverlay003");
    return mixed != 0;
}
// Asks each factory until one knows the interface, and keeps it in two places.
EXPORT void ConnectFirst(Factory *factories, int count) {
    for (int i = 0; i < count; i++) {
        if (!input) input_copy = input = (Interface *)factories[i]("InputSystemVersion001", 0);
    }
}
EXPORT void UseFallback() { mixed = g_fallback; }
EXPORT void Disconnect() {
    engine = 0;
    trace = 0;
}
EXPORT int AskEngine(int which) {
    int wide, tall;
    engine->Call<5, void>(&wide, &tall);
    if (engine->Call<11, bool>()) engine->Call<7, void>("toggleconsole");
    trace->Call<0, int>(&g_out, &g_count);
    return engine->Call<9, int>(which) + wide * tall;
}
// The first methods are those of a base, and the second table is that of another one.
EXPORT int AskFiles(void *factory) {
    if (!files->Call<0, bool>(factory)) return 0;
    void *file = files->second.Call<2, void *>("scripts/list.txt", "rb", "GAME");
    return files->second.Call<7, unsigned>(file);
}
EXPORT int AskInput() { return input->Call<10, int>() + input_copy->Call<16, int>(); }
// Branches of the engine that ask for all of these disagree on the later methods.
EXPORT int AskSurface(int color) {
    surface->Call<5, void>();
    surface->Call<150, void>(color);
    return surface->Call<3, int>();
}
EXPORT int AskOthers(int which) {
    return mixed->Call<4, int>(which) + found->Call<4, int>(2) + unknown->Call<4, int>(3);
}

// --- Console variables and commands ---

class ConCommandBase {
public:
    virtual ~ConCommandBase() {}
    virtual bool IsCommand() const;
    virtual bool IsFlagSet(int flag) const;
    virtual const char *GetName() const;
    HELPER ConCommandBase(const char *name, const char *help, int flags);
    ConCommandBase *next;
    bool registered;
    const char *name;
    const char *help;
    int flags;
};
class IConVar {
public:
    virtual void SetValue(float value) = 0;
    virtual void SetValue(int value) = 0;
};
class ConVar : public ConCommandBase, public IConVar {
public:
    ~ConVar() override { delete text; }
    virtual void ChangeValue(float value);
    bool IsCommand() const override;
    void SetValue(float value) override;
    void SetValue(int value) override;
    HELPER ConVar(const char *name, const char *value, int flags, const char *help);
    ConVar *parent;
    const char *initial;
    char *text;
    int length;
    float number;
    int whole;
    bool has_min;
    float min;
    bool has_max;
    float max;
    void *changed;
};
class ConCommand : public ConCommandBase {
public:
    bool IsCommand() const override;
    HELPER ConCommand(const char *name, void (*run)(), const char *help, int flags);
    void (*run)();
};
bool ConCommandBase::IsCommand() const { return registered; }
bool ConCommandBase::IsFlagSet(int flag) const { return (flags & flag) != 0; }
const char *ConCommandBase::GetName() const { return name; }
bool ConVar::IsCommand() const { return parent == 0; }
bool ConCommand::IsCommand() const { return run != 0; }
void ConVar::SetValue(float value) {
    if (parent->has_min && value < parent->min) value = parent->min;
    if (parent->has_max && value > parent->max) value = parent->max;
    parent->number = value;
    parent->whole = (int)value;
}
void ConVar::SetValue(int value) {
    parent->number = (float)value;
    parent->whole = value * g_count;
}
void ConVar::ChangeValue(float value) {
    number = value * g_out;
    whole = (int)number + g_count;
}
static ConCommandBase *g_registered;
ConCommandBase::ConCommandBase(const char *called, const char *text, int bits)
    : next(g_registered), registered(false), name(called), help(text), flags(bits) {
    g_registered = this;
}
ConVar::ConVar(const char *name, const char *value, int flags, const char *help)
    : ConCommandBase(name, help, flags), parent(this), initial(value), text(0), length(g_count),
      number(g_out), whole(g_count), has_min(false), min(0), has_max(false), max(0), changed(0) {}
ConCommand::ConCommand(const char *name, void (*callback)(), const char *help, int flags)
    : ConCommandBase(name, help, flags), run(callback) {}

static ConVar cl_drawhud("cl_drawhud", "1", 0, "Draw the display");
static ConVar cl_scale("cl_scale", "1.5", 0, "Its scale");
// Two parts of a program can each have theirs.
static ConVar first_twin("sv_twin", "0", 0, "");
static ConVar second_twin("sv_twin", "0", 0, "");
static ConCommand attack("+attack", ReadInt, "Fire", 0);
static ConCommand reload("reload", ReadInt, "Reload", 0);
// Which name counts depends on what runs, so neither does.
alignas(ConVar) static char g_either[sizeof(ConVar)];
EXPORT void NameOne() { new (g_either) ConVar("cl_one", "0", 0, ""); }
EXPORT void NameOther() { new (g_either) ConVar("cl_other", "0", 0, ""); }
// Made at an address only known later.
EXPORT ConVar *NameAt(void *place) { return new (place) ConVar("cl_somewhere", "0", 0, ""); }

EXPORT float ReadVariables() {
    if (!cl_drawhud.parent->whole) return 0;
    return cl_scale.parent->number;
}
EXPORT int ReadTwins() { return first_twin.parent->whole + second_twin.parent->whole; }
EXPORT int ReadEither() { return ((ConVar *)g_either)->parent->whole; }
EXPORT bool ReadCommands() { return attack.run == reload.run && attack.registered; }

// The runtime goes through the list of constructors that the linker puts between these.
typedef void (*Initializer)();
__declspec(allocate(".CRT$XCA")) extern const Initializer first_initializer[] = {0};
__declspec(allocate(".CRT$XCZ")) extern const Initializer last_initializer[] = {0};
EXPORT NOINLINE void _initterm(const Initializer *from, const Initializer *to) {
    for (; from != to; from++) {
        if (*from) (*from)();
    }
}

extern "C" int __stdcall _DllMainCRTStartup(void *, unsigned long, void *) {
    _initterm(first_initializer, last_initializer);
    Init_DT_Entity();
    Init_DT_Local();
    Init_DT_LocalPlayerExclusive();
    Init_DT_Player();
    Init_DT_Rules();
    Init_DT_RulesProxy();
    Describe_g_entity_map();
    Describe_g_player_map();
    Describe_g_shared_map();
    Describe_g_monster_map();
    return 1;
}
