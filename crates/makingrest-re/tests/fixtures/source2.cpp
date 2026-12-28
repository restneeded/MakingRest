// A module like those of Source 2, for the live test of what its schema and its list of
// interfaces prove. The shapes of the data and code are those found in Counter-Strike 2.
//
// With `OTHER_LAYOUT` the records of the schema are laid out differently, as another version of
// the engine might have them. No version writes down which layout it uses.
#define EXPORT extern "C" __declspec(dllexport)
#define NOINLINE __attribute__((noinline))
typedef decltype(sizeof(0)) size_type;
#define offset_of(type, member) __builtin_offsetof(type, member)
#pragma clang diagnostic ignored "-Winvalid-offsetof"

void operator delete(void *, size_type) noexcept {}

extern "C" int _fltused = 0;
extern "C" int _purecall() { return 0; }
// MSVC RTTI descriptors point at the vftable of type_info, which the C++ runtime normally
// supplies.
extern "C" void type_info_method() {}
__asm__(".section .rdata,\"dr\"\n"
        ".p2align 3\n"
        ".globl \"??_7type_info@@6B@\"\n"
        "\"??_7type_info@@6B@\":\n.quad type_info_method\n.text\n");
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

// --- The schema ---

struct Field {
#ifdef OTHER_LAYOUT
    const char *name;
    int offset;
    int metadata_count;
    size_type type;
    void *metadata;
    void *owner;
#else
    const char *name;
    size_type type;
    int offset;
    int metadata_count;
    void *metadata;
#endif
};
struct Base {
    int offset;
    const void *record;
};
struct Record {
#ifdef OTHER_LAYOUT
    const char *name;
    const char *module;
    int size;
    int unused;
    short field_count;
    unsigned char alignment, base_count;
    const Field *fields;
    const Base *bases;
#else
    void *binding;
    const char *name;
    const char *module;
    void *unused;
    int size;
    short field_count, metadata_count;
    unsigned char alignment, base_count;
    short depth;
    int flags;
    const Field *fields;
    void *metadata;
    const Base *bases;
#endif
};
#define RECORD(record, type, base)                                                                 \
    EXPORT Record record;                                                                          \
    Record record = {                                                                              \
        RECORD_START #type, 0, RECORD_SIZE(type) sizeof(type##_fields) / sizeof(Field),             \
        RECORD_REST type##_fields, RECORD_END base};
#ifdef OTHER_LAYOUT
#define FIELD(type, member) {#member, (int)offset_of(type, member), 0, 0xf00000000000000a, 0, 0}
#define RECORD_START
#define RECORD_SIZE(type) sizeof(type), 0x7000000,
#define RECORD_REST 8, 1,
#define RECORD_END
#else
#define FIELD(type, member) {#member, 0xf00000000000000a, (int)offset_of(type, member), 0, 0}
#define RECORD_START 0,
#define RECORD_SIZE(type) 0, sizeof(type),
#define RECORD_REST 0, 8, 1, -1, 0,
#define RECORD_END 0,
#endif

struct Vector {
    float x, y, z;
};
volatile int g_amount;
volatile float g_time;

class C_BaseEntity {
public:
    virtual int Damage(int amount);
    virtual void Think(float time);
    int m_iHealth;
    int m_iMaxHealth;
    bool m_bAlive;
    float m_flSpeed;
    Vector m_vecOrigin;
    int unlisted;
};
class C_BasePlayer : public C_BaseEntity {
public:
    int Damage(int amount) override;
    unsigned char m_iTeam;
    int m_iAmmo;
    long long m_steamID;
};
class C_Weapon {
public:
    virtual int Fire(int count);
    int m_iClip;
    float m_flNextAttack;
};
// The schema has two of this name, for classes in different namespaces.
class C_Twin {
public:
    virtual int Count(int by);
    int m_first;
    int m_second;
};
// It is not in the schema at all.
class C_Hidden {
public:
    virtual int Count(int by);
    int m_secret;
};
static Field C_BaseEntity_fields[] = {
    FIELD(C_BaseEntity, m_iHealth), FIELD(C_BaseEntity, m_iMaxHealth),
    FIELD(C_BaseEntity, m_bAlive), FIELD(C_BaseEntity, m_flSpeed), FIELD(C_BaseEntity, m_vecOrigin)};
static Field C_BasePlayer_fields[] = {FIELD(C_BasePlayer, m_iTeam), FIELD(C_BasePlayer, m_iAmmo),
                                      FIELD(C_BasePlayer, m_steamID)};
static Field C_Weapon_fields[] = {FIELD(C_Weapon, m_iClip), FIELD(C_Weapon, m_flNextAttack)};
static Field C_Twin_fields[] = {FIELD(C_Twin, m_first), FIELD(C_Twin, m_second)};
RECORD(C_BaseEntity_record, C_BaseEntity, 0)
RECORD(C_BasePlayer_record, C_BasePlayer, 0)
RECORD(C_Weapon_record, C_Weapon, 0)
RECORD(C_Twin_record, C_Twin, 0)
// In the file, and not a copy that is only made at load.
RECORD(other_record, C_Twin, 0)

int C_BaseEntity::Damage(int amount) {
    if (!m_bAlive) return unlisted;
    m_iHealth -= amount * g_amount;
    return m_iMaxHealth;
}
void C_BaseEntity::Think(float time) {
    m_flSpeed *= time;
    m_vecOrigin.z += time;
}
int C_BasePlayer::Damage(int amount) {
    m_iAmmo -= amount;
    m_steamID += g_amount;
    return m_iHealth + m_iTeam;
}
int C_Weapon::Fire(int count) {
    m_iClip -= count;
    m_flNextAttack = g_time;
    return m_iClip;
}
int C_Twin::Count(int by) { return m_second += by * g_amount; }
int C_Hidden::Count(int by) { return m_secret += by * g_amount; }
EXPORT C_BaseEntity g_entity;
C_BaseEntity g_entity;
EXPORT C_BasePlayer g_player;
C_BasePlayer g_player;
EXPORT C_Weapon g_weapon;
C_Weapon g_weapon;
EXPORT C_Twin g_twin;
C_Twin g_twin;
EXPORT C_Hidden g_hidden;
C_Hidden g_hidden;

// --- Interfaces ---

struct Interface {
    void *const *methods;
    template <int slot, class R, class... Args> R Call(Args... args) {
        return ((R(*)(Interface *, Args...))methods[slot])(this, args...);
    }
};
typedef void *(*Factory)(const char *name, int *result);
static Interface *g_schema;
static Interface *g_input;
static Interface *g_client;
static Interface *g_loose;
struct Listed {
    const char *name;
    Interface **global;
};
static const Listed g_interfaces[] = {
    {"SchemaSystem_001", &g_schema}, {"InputSystemVersion001", &g_input}, {"Source2Client002", &g_client}};
// Nothing goes through these.
extern "C" __declspec(dllexport) const Listed g_unread[];
const Listed g_unread[] = {{"Localize_001", &g_loose}, {"FontManager_001", &g_loose}};

EXPORT void ConnectInterfaces(Factory *factories, int count) {
    for (int i = 0; i < count; i++) {
#pragma clang loop unroll(disable)
        for (const Listed &one : g_interfaces) {
            if (!*one.global) *one.global = (Interface *)factories[i](one.name, 0);
        }
    }
}
// The name of the second is from Source 1, but its methods are not.
EXPORT int AskInterfaces(int which) {
    return g_schema->Call<4, int>(which) + g_input->Call<3, int>() + g_client->Call<12, int>(which);
}
EXPORT int AskLoose() { return g_loose->Call<4, int>(); }
EXPORT void SetLoose(Interface *to) { g_loose = to; }

extern "C" int _DllMainCRTStartup(void *, unsigned long, void *) { return 1; }
