// A module that registers its types like a game on Unreal Engine, for the live test of property,
// function, class and enum names. It is built once for each layout the tables have had:
// UE_LAYOUT 1 is that of 4.27, 2 that of 5.1, and 3 that of 5.4. The structures and the shapes
// of the code are those found in released games on these versions.
typedef unsigned char uint8;
typedef unsigned short uint16;
typedef unsigned int uint32;
typedef unsigned long long uint64;
typedef long long int64;
typedef decltype(sizeof(0)) size_type;
#define NOINLINE __attribute__((noinline))
// Called as if it were in another file, with all of its arguments.
#define HELPER __attribute__((noinline, weak))
#define EXPORT extern "C" __declspec(dllexport)
#define offset_of(type, member) __builtin_offsetof(type, member)
#pragma clang diagnostic ignored "-Winvalid-offsetof"
inline void *operator new(size_type, void *place) noexcept { return place; }
void operator delete(void *) noexcept {}
void operator delete(void *, size_type) noexcept {}
extern "C" int _fltused = 0;
extern "C" int _purecall() { return 0; }

volatile float g_out;
volatile int g_count;

// --- The engine ---

struct UClass;
struct UObject;
struct FName {
    uint32 index, number;
};
struct FString {
    char16_t *data;
    int count, max;
};
template <class T> struct TArray {
    T *data;
    int count, max;
};
struct FFrame {
    void *table;
    bool flags[8];
    void *node;
    UObject *object;
    uint8 *code;
    uint8 *locals;
    void *recent;
    uint8 *recent_address;
};
struct FObjectInitializer {
    UObject *object;
};
typedef void (*Native)(UObject *, FFrame &, void *);
struct NativePair {
    const char *name;
    Native function;
};
typedef UObject *(*Link)();
typedef void (*SetBit)(void *);
struct FunctionLink {
    Link create;
    const char *name;
};

enum Kind : uint32 {
    Byte = 0x00,
    Int = 0x03,
    Float = 0x0a,
    Bool = 0x0c,
    Object = 0x12,
    Name = 0x14,
    Str = 0x15,
    Array = 0x16,
    Struct = 0x19,
    Enum = 0x1e,
#if UE_LAYOUT == 1
    NativeBool = 0x2c,
#else
    NativeBool = 0x4c,
#endif
};
const uint32 NATIVE = 0x45;
const uint64 PARM = 0x80, OUT = 0x100, RETURN = 0x400;

// One table fits all kinds here, since the engine only reads what the kind has.
struct Property {
    const char *name;
    const char *notify;
    uint64 flags;
    uint32 kind;
    uint32 object_flags;
#if UE_LAYOUT == 1
    int count;
    int offset;
    union {
        Link link;
        uint64 outer_size;
    };
    SetBit set;
#elif UE_LAYOUT == 2
    int count;
    void *setter, *getter;
    int offset;
    union {
        Link link;
        uint64 outer_size;
    };
    SetBit set;
#else
    void *setter, *getter;
    uint16 count;
    uint16 offset;
    uint32 outer_size;
    union {
        Link link;
        SetBit set;
    };
#endif
};
#if UE_LAYOUT == 1
#define PROPERTY(name, flags, kind, count, offset, link) {name, 0, flags, kind, NATIVE, count, offset, {link}, 0}
#define BOOLEAN(name, kind, type, set) {name, 0, 1, kind, NATIVE, 1, 1, {(Link)sizeof(type)}, set}
#elif UE_LAYOUT == 2
#define PROPERTY(name, flags, kind, count, offset, link)                                           \
    {name, 0, flags, kind, NATIVE, count, 0, 0, offset, {link}, 0}
#define BOOLEAN(name, kind, type, set) {name, 0, 1, kind, NATIVE, 1, 0, 0, 1, {(Link)sizeof(type)}, set}
#else
#define PROPERTY(name, flags, kind, count, offset, link)                                           \
    {name, 0, flags, kind, NATIVE, 0, 0, count, offset, 0, {link}}
#define BOOLEAN(name, kind, type, set) {name, 0, 1, kind, NATIVE, 0, 0, 1, 1, sizeof(type), {(Link)set}}
#endif

struct ClassParams {
    Link getter;
    const char *config;
    const bool *info;
    const Link *needed;
    const FunctionLink *functions;
    const Property *const *properties;
    const void *interfaces;
#if UE_LAYOUT == 3
    uint32 needed_count : 4;
    uint32 function_count : 11;
    uint32 property_count : 11;
    uint32 interface_count : 6;
#else
    int needed_count, function_count, property_count, interface_count;
#endif
    uint32 flags;
};
struct StructParams {
    Link outer, base;
    void *(*operations)();
    const char *name;
#if UE_LAYOUT == 3
    const Property *const *properties;
    uint16 property_count, size;
    uint8 alignment;
    uint32 object_flags, flags;
#else
    uint64 size, alignment;
    const Property *const *properties;
    int property_count;
    uint32 object_flags, flags;
#endif
};
struct Enumerator {
    const char *name;
    int64 value;
};
struct EnumParams {
    Link outer;
    void *(*display)(int);
    const char *name;
    const char *code_name;
    const Enumerator *values;
#if UE_LAYOUT == 3
    uint32 object_flags;
    uint16 count;
    uint8 flags, form;
#else
    int count;
    uint32 object_flags;
    uint8 flags, form;
#endif
};
struct FunctionParams {
    Link outer, base;
    const char *name;
    const char *owner, *delegate;
#if UE_LAYOUT != 3
    uint64 size;
#endif
    const Property *const *properties;
#if UE_LAYOUT == 3
    uint16 property_count, size;
#else
    int property_count;
#endif
    uint32 object_flags;
    uint32 flags;
};

static UObject *g_made[64];
static const void *volatile g_last;
HELPER void ConstructUClass(UObject *&out, const ClassParams &from) { g_last = &from, out = (UObject *)&out; }
HELPER void ConstructStruct(UObject *&out, const StructParams &from) { g_last = &from, out = (UObject *)&out; }
HELPER void ConstructEnum(UObject *&out, const EnumParams &from) { g_last = &from, out = (UObject *)&out; }
HELPER void ConstructFunction(UObject **out, const FunctionParams &from) { g_last = &from, *out = (UObject *)out; }
HELPER void RegisterFunctions(UClass *type, const NativePair *all, int count) {
    g_last = type;
    g_last = all;
    g_count = count;
}
HELPER void GetPrivateStaticClassBody(const char16_t *package, const char16_t *name, UClass *&out,
                                      void (*natives)(), uint32 size, uint32 alignment, uint32 flags,
                                      uint64 casts, const char16_t *config,
                                      void (*make)(const FObjectInitializer &), void *(*helper)(void *),
                                      void *statics, UClass *(*base)(), UClass *(*within)()) {
    g_last = package, g_last = name, g_last = (void *)natives, g_last = config, g_last = (void *)make;
    g_last = (void *)helper, g_last = statics, g_last = (void *)base, g_last = (void *)within;
    g_count = size + alignment + flags + (int)casts;
    out = (UClass *)&out;
}
void *Helper(void *) { return 0; }

// Makes `type::StaticClass`, which hands the engine all there is to know but the properties.
#define REGISTER(type, package, name, base)                                                        \
    static UClass *g_class_##type;                                                                 \
    static void Make_##type(const FObjectInitializer &from) { new (from.object) type(from); }      \
    void Natives_##type();                                                                         \
    UClass *type::StaticClass() {                                                                  \
        if (!g_class_##type)                                                                       \
            GetPrivateStaticClassBody(package, name, g_class_##type, Natives_##type, sizeof(type), \
                                      alignof(type), 0x10000000, 0, u"Engine", Make_##type,        \
                                      Helper, (void *)&g_count, base::StaticClass,                 \
                                      UObject::StaticClass);                                       \
        return g_class_##type;                                                                     \
    }                                                                                              \
    NOINLINE UObject *Get_##type() { return (UObject *)type::StaticClass(); }
#define CONSTRUCT(kind, slot, function, params)                                                    \
    NOINLINE UObject *function() {                                                                 \
        if (!g_made[slot]) kind(g_made[slot], params);                                             \
        return g_made[slot];                                                                       \
    }

// --- The game's types ---

struct UObject {
    virtual void Destroy();
    virtual int Count(int by);
    HELPER explicit UObject(const FObjectInitializer &);
    static UClass *StaticClass();
    uint32 flags;
    int index;
    UClass *type;
    FName name;
    UObject *outer;
};
enum class ETeam : uint8 { None = 0, Red = 1, Blue = 4, ETeam_MAX = 5 };
enum EMood : uint8 { MOOD_Calm = 0, MOOD_Angry = 2, MOOD_MAX = 256 & 255 };
struct FVector {
    float X, Y, Z;
};
struct FDamage {
    float Amount;
    int Hits;
};
struct FHeavyDamage : FDamage {
    FVector Push;
};
// Two parts of the game each have one of these, so neither is named.
struct FSlot {
    int Index;
};
struct AWeapon;
struct AActor : UObject {
    HELPER explicit AActor(const FObjectInitializer &);
    static UClass *StaticClass();
    int Count(int by) override;
    virtual void Hit(float amount);
    uint8 bHidden : 1;
    uint8 bCanBeDamaged : 1;
    uint8 bReplicates : 1;
    bool bAlive;
    ETeam Team;
    EMood Mood;
    float Health;
    int hidden_from_tables;
    FVector Location;
    int Ammo[4];
    AActor *Owner;
    TArray<AActor *> Children;
    FString Title;
};
struct APawn : AActor {
    HELPER explicit APawn(const FObjectInitializer &);
    static UClass *StaticClass();
    int Count(int by) override;
    void Hit(float amount) override;
    virtual float Speed(float scale);
    float MaxSpeed;
    FHeavyDamage LastDamage;
    FSlot Slot;
    AWeapon *Weapon;
};
struct AWeapon : AActor {
    HELPER explicit AWeapon(const FObjectInitializer &);
    static UClass *StaticClass();
    void Hit(float amount) override;
    int Rounds;
};
// Never made by a constructor of its own that can be told apart.
struct UData : UObject {
    using UObject::UObject;
    static UClass *StaticClass();
    int Score;
};

UObject::UObject(const FObjectInitializer &) : flags(1), index(g_count), type(0), name(), outer(0) {}
AActor::AActor(const FObjectInitializer &from) : UObject(from) { Health = g_out, Owner = 0; }
APawn::APawn(const FObjectInitializer &from) : AActor(from) { MaxSpeed = g_out, Weapon = 0; }
AWeapon::AWeapon(const FObjectInitializer &from) : AActor(from) { Rounds = g_count; }

void UObject::Destroy() { flags |= 0x8000, g_count = index; }
int UObject::Count(int by) { return index * g_count + by; }
int AActor::Count(int by) { return Ammo[2] * g_count + by + (bCanBeDamaged ? 5 : g_count); }
void AActor::Hit(float amount) {
    if (Team != ETeam::Blue) Health -= amount * g_out;
    g_count = bAlive;
}
int APawn::Count(int by) { return LastDamage.Hits + by * g_count + (Owner ? Owner->Ammo[1] : 3); }
void APawn::Hit(float amount) {
    LastDamage.Amount = amount, LastDamage.Push.Z = g_out;
    Health -= amount * g_out;
    if (Weapon) Weapon->Rounds = g_count;
}
float APawn::Speed(float scale) { return MaxSpeed * scale + Location.Y * g_out; }
void AWeapon::Hit(float amount) { Rounds -= (int)amount * g_count, Mood = MOOD_Angry; }

#define PARAMS(frame) (frame.code += !!frame.code)
void execSetHealth(UObject *context, FFrame &stack, void *) {
    AActor *self = (AActor *)context;
    float value = *(float *)stack.locals;
    PARAMS(stack);
    if (self->bCanBeDamaged) self->Health = value * g_out;
}
void execGetTeam(UObject *context, FFrame &stack, void *result) {
    PARAMS(stack);
    *(ETeam *)result = ((AActor *)context)->bHidden ? ETeam::None : ((AActor *)context)->Team;
}
void execFindActor(UObject *, FFrame &stack, void *result) {
    PARAMS(stack);
    *(AActor **)result = *(AActor **)(stack.locals + 8);
}
// The linker made one of two functions that do the same.
void execReload(UObject *context, FFrame &stack, void *) {
    PARAMS(stack);
    ((AActor *)context)->Ammo[0] = g_count * 7;
}
void execGetSpeed(UObject *context, FFrame &stack, void *result) {
    PARAMS(stack);
    *(float *)result = ((APawn *)context)->MaxSpeed * ((APawn *)context)->Health;
}

UObject *Package() { return g_made[63]; }
UObject *Get_UObject();
UObject *Get_AActor();
UObject *Get_APawn();
UObject *Get_AWeapon();
UObject *Get_UData();
UObject *Construct_UObject();
UObject *Construct_AActor();
UObject *Construct_APawn();
UObject *Construct_AWeapon();
UObject *Construct_UData();

// --- Enums ---

static const Enumerator g_team_values[] = {
    {"ETeam::None", 0}, {"ETeam::Red", 1}, {"ETeam::Blue", 4}, {"ETeam::ETeam_MAX", 5}};
static const Enumerator g_mood_values[] = {{"MOOD_Calm", 0}, {"MOOD_Angry", 2}, {"MOOD_MAX", 256}};
#if UE_LAYOUT == 3
#define ENUM_COUNT(count) NATIVE, count, 0, 1
#else
#define ENUM_COUNT(count) count, NATIVE, 0, 1
#endif
static const EnumParams g_team = {Package, 0, "ETeam", "ETeam", g_team_values, ENUM_COUNT(4)};
static const EnumParams g_mood = {Package, 0, "EMood", "EMood", g_mood_values, ENUM_COUNT(3)};
CONSTRUCT(ConstructEnum, 0, Construct_ETeam, g_team)
CONSTRUCT(ConstructEnum, 1, Construct_EMood, g_mood)

// --- Structs ---

#define LIST(name, ...) static const Property *const name[] = {__VA_ARGS__};
static const Property p_x = PROPERTY("X", 1, Float, 1, 0, 0);
static const Property p_y = PROPERTY("Y", 1, Float, 1, 4, 0);
static const Property p_z = PROPERTY("Z", 1, Float, 1, 8, 0);
LIST(g_vector_list, &p_x, &p_y, &p_z)
static const Property p_amount = PROPERTY("Amount", 1, Float, 1, 0, 0);
static const Property p_hits = PROPERTY("Hits", 1, Int, 1, 4, 0);
LIST(g_damage_list, &p_amount, &p_hits)
UObject *Construct_FVector();
UObject *Construct_FDamage();
static const Property p_push = PROPERTY("Push", 1, Struct, 1, offset_of(FHeavyDamage, Push), Construct_FVector);
LIST(g_heavy_list, &p_push)
static const Property p_slot_index = PROPERTY("Index", 1, Int, 1, 0, 0);
static const Property p_slot_other = PROPERTY("Other", 1, Int, 1, 0, 0);
LIST(g_slot_list, &p_slot_index)
LIST(g_other_slot_list, &p_slot_other)
#if UE_LAYOUT == 3
#define STRUCTURE(name, base, type, list, count) {Package, base, 0, name, list, count, sizeof(type), 4, NATIVE, 1}
#else
#define STRUCTURE(name, base, type, list, count) {Package, base, 0, name, sizeof(type), 4, list, count, NATIVE, 1}
#endif
static const StructParams g_vector = STRUCTURE("Vector", 0, FVector, g_vector_list, 3);
static const StructParams g_damage = STRUCTURE("Damage", 0, FDamage, g_damage_list, 2);
static const StructParams g_heavy = STRUCTURE("HeavyDamage", Construct_FDamage, FHeavyDamage, g_heavy_list, 1);
static const StructParams g_slot = STRUCTURE("Slot", 0, FSlot, g_slot_list, 1);
static const StructParams g_other_slot = STRUCTURE("Slot", 0, FSlot, g_other_slot_list, 1);
CONSTRUCT(ConstructStruct, 2, Construct_FVector, g_vector)
CONSTRUCT(ConstructStruct, 3, Construct_FDamage, g_damage)
CONSTRUCT(ConstructStruct, 4, Construct_FHeavyDamage, g_heavy)
CONSTRUCT(ConstructStruct, 5, Construct_FSlot, g_slot)
CONSTRUCT(ConstructStruct, 6, Construct_FOtherSlot, g_other_slot)

// --- Functions ---

#if UE_LAYOUT == 3
#define FUNCTION(owner, name, list, count, flags) {owner, 0, name, 0, 0, list, count, 16, NATIVE, flags}
#else
#define FUNCTION(owner, name, list, count, flags) {owner, 0, name, 0, 0, 16, list, count, NATIVE, flags}
#endif
#define MAKE_FUNCTION(slot, function, params)                                                      \
    NOINLINE UObject *function() {                                                                 \
        if (!g_made[slot]) ConstructFunction(&g_made[slot], params);                               \
        return g_made[slot];                                                                       \
    }
static const Property p_value = PROPERTY("Value", PARM, Float, 1, 0, 0);
LIST(g_set_health_list, &p_value)
static const Property p_team_under = PROPERTY("UnderlyingType", 0, Byte, 1, 0, 0);
static const Property p_team_result = PROPERTY("ReturnValue", PARM | OUT | RETURN, Enum, 1, 0, Construct_ETeam);
LIST(g_get_team_list, &p_team_under, &p_team_result)
static const Property p_find_name = PROPERTY("ActorName", PARM, Name, 1, 0, 0);
static const Property p_find_result = PROPERTY("ReturnValue", PARM | OUT | RETURN, Object, 1, 8, Get_AActor);
LIST(g_find_list, &p_find_name, &p_find_result)
static const Property p_speed_result = PROPERTY("ReturnValue", PARM | OUT | RETURN, Float, 1, 0, 0);
LIST(g_speed_list, &p_speed_result)
static const FunctionParams g_set_health = FUNCTION(Construct_AActor, "SetHealth", g_set_health_list, 1, 0x400);
static const FunctionParams g_get_team = FUNCTION(Construct_AActor, "GetTeam", g_get_team_list, 2, 0x400);
static const FunctionParams g_find = FUNCTION(Construct_AActor, "FindActor", g_find_list, 2, 0x2400);
static const FunctionParams g_actor_reload = FUNCTION(Construct_AActor, "Reload", 0, 0, 0x400);
static const FunctionParams g_get_speed = FUNCTION(Construct_APawn, "GetSpeed", g_speed_list, 1, 0x400);
static const FunctionParams g_pawn_reload = FUNCTION(Construct_APawn, "Refill", 0, 0, 0x400);
MAKE_FUNCTION(10, Function_SetHealth, g_set_health)
MAKE_FUNCTION(11, Function_GetTeam, g_get_team)
MAKE_FUNCTION(12, Function_FindActor, g_find)
MAKE_FUNCTION(13, Function_ActorReload, g_actor_reload)
MAKE_FUNCTION(14, Function_GetSpeed, g_get_speed)
MAKE_FUNCTION(15, Function_PawnRefill, g_pawn_reload)

// --- Classes ---

void Natives_UObject() {}
void Natives_AWeapon() { g_count = 1; }
void Natives_UData() { g_count = 2; }
void Natives_AActor() {
    static const NativePair all[] = {{"FindActor", execFindActor}, {"GetTeam", execGetTeam},
                                     {"Reload", execReload}, {"SetHealth", execSetHealth}};
    RegisterFunctions(AActor::StaticClass(), all, 4);
}
void Natives_APawn() {
    static const NativePair all[] = {{"GetSpeed", execGetSpeed}, {"Refill", execReload}};
    RegisterFunctions(APawn::StaticClass(), all, 2);
}
REGISTER(UObject, u"/Script/CoreUObject", u"Object", UObject)
REGISTER(AActor, u"/Script/Engine", u"Actor", UObject)
REGISTER(APawn, u"/Script/Engine", u"Pawn", AActor)
REGISTER(AWeapon, u"/Script/Game", u"Weapon", AActor)
REGISTER(UData, u"/Script/Game", u"Data", UObject)

void SetHidden(void *at) { ((AActor *)at)->bHidden = 1; }
void SetDamaged(void *at) { ((AActor *)at)->bCanBeDamaged = 1; }
void SetReplicates(void *at) { ((AActor *)at)->bReplicates = 1; }
void SetAlive(void *at) { ((AActor *)at)->bAlive = 1; }
#define MEMBER(type, member, kind, link)                                                           \
    PROPERTY(#member, 1, kind, 1, offset_of(type, member), link)
static const Property p_hidden = BOOLEAN("bHidden", Bool, AActor, SetHidden);
static const Property p_damaged = BOOLEAN("bCanBeDamaged", Bool, AActor, SetDamaged);
static const Property p_replicates = BOOLEAN("bReplicates", Bool, AActor, SetReplicates);
static const Property p_alive = BOOLEAN("bAlive", NativeBool, AActor, SetAlive);
static const Property p_team = MEMBER(AActor, Team, Enum, Construct_ETeam);
static const Property p_mood = MEMBER(AActor, Mood, Byte, Construct_EMood);
static const Property p_health = MEMBER(AActor, Health, Float, 0);
static const Property p_location = MEMBER(AActor, Location, Struct, Construct_FVector);
static const Property p_ammo = PROPERTY("Ammo", 1, Int, 4, offset_of(AActor, Ammo), 0);
static const Property p_owner = MEMBER(AActor, Owner, Object, Get_AActor);
static const Property p_child = PROPERTY("Children", 0, Object, 1, 0, Get_AActor);
static const Property p_children = MEMBER(AActor, Children, Array, 0);
static const Property p_title = MEMBER(AActor, Title, Str, 0);
LIST(g_actor_list, &p_hidden, &p_damaged, &p_replicates, &p_alive, &p_team_under, &p_team, &p_mood, &p_health,
     &p_location, &p_ammo, &p_owner, &p_child, &p_children, &p_title)
static const Property p_max_speed = MEMBER(APawn, MaxSpeed, Float, 0);
static const Property p_last = MEMBER(APawn, LastDamage, Struct, Construct_FHeavyDamage);
static const Property p_slot = MEMBER(APawn, Slot, Struct, Construct_FSlot);
static const Property p_weapon = MEMBER(APawn, Weapon, Object, Get_AWeapon);
LIST(g_pawn_list, &p_max_speed, &p_last, &p_slot, &p_weapon)
static const Property p_rounds = MEMBER(AWeapon, Rounds, Int, 0);
LIST(g_weapon_list, &p_rounds)
static const Property p_score = MEMBER(UData, Score, Int, 0);
LIST(g_data_list, &p_score)

static const bool g_info = false;
static const Link g_object_needs[] = {Package};
static const Link g_actor_needs[] = {Construct_UObject, Package};
static const Link g_pawn_needs[] = {Construct_AActor, Package};
static const FunctionLink g_actor_functions[] = {{Function_FindActor, "FindActor"}, {Function_GetTeam, "GetTeam"},
                                                 {Function_ActorReload, "Reload"},
                                                 {Function_SetHealth, "SetHealth"}};
static const FunctionLink g_pawn_functions[] = {{Function_GetSpeed, "GetSpeed"}, {Function_PawnRefill, "Refill"}};
static const ClassParams g_object = {Get_UObject, 0, &g_info, g_object_needs, 0, 0, 0, 1, 0, 0, 0, 0xa0};
static const ClassParams g_actor = {Get_AActor, "Engine", &g_info, g_actor_needs, g_actor_functions, g_actor_list,
                                    0, 2, 4, 14, 0, 0xa4};
static const ClassParams g_pawn = {Get_APawn, "Game", &g_info, g_pawn_needs, g_pawn_functions, g_pawn_list,
                                   0, 2, 2, 4, 0, 0xa4};
static const ClassParams g_weapon = {Get_AWeapon, "Engine", &g_info, g_pawn_needs, 0, g_weapon_list,
                                     0, 2, 0, 1, 0, 0xa4};
static const ClassParams g_data = {Get_UData, 0, &g_info, g_actor_needs, 0, g_data_list, 0, 2, 0, 1, 0, 0xa0};
CONSTRUCT(ConstructUClass, 20, Construct_UObject, g_object)
CONSTRUCT(ConstructUClass, 21, Construct_AActor, g_actor)
CONSTRUCT(ConstructUClass, 22, Construct_APawn, g_pawn)
CONSTRUCT(ConstructUClass, 23, Construct_AWeapon, g_weapon)
CONSTRUCT(ConstructUClass, 24, Construct_UData, g_data)

EXPORT void RegisterAll() {
    Construct_UObject();
    Construct_AActor();
    Construct_APawn();
    Construct_AWeapon();
    Construct_UData();
    Construct_FOtherSlot();
}
extern "C" int __stdcall _DllMainCRTStartup(void *, unsigned long, void *) { return 1; }
