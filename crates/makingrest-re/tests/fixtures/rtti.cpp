// A small game-like module for the live Ghidra quality test: virtual methods that only
// RTTI can attribute to a class, a shared base, and a second base at an offset.
extern "C" int _fltused = 0;
extern "C" int _DllMainCRTStartup(void *, unsigned long, void *) { return 1; }
void operator delete(void *) noexcept {}
void operator delete(void *, unsigned long long) noexcept {}
extern "C" int _purecall() { return 0; }

// MSVC RTTI descriptors point at the vftable of type_info, which the C++ runtime normally
// supplies.
extern "C" void type_info_method() {}
__asm__(".section .rdata,\"dr\"\n"
        ".p2align 3\n"
        ".globl \"??_7type_info@@6B@\"\n"
        "\"??_7type_info@@6B@\":\n"
        ".quad type_info_method\n"
        ".text\n");
class type_info {
public:
    virtual ~type_info();
};
// Uses the descriptor of type_info itself, which Ghidra looks for first.
class RuntimeType : public type_info {
public:
    ~RuntimeType();
};
RuntimeType::~RuntimeType() {}
type_info::~type_info() {}
extern "C" __declspec(dllexport) RuntimeType runtime_type;
RuntimeType runtime_type;

#define NOINLINE __declspec(noinline)

extern "C" {
volatile long long g_ticks;
volatile int g_score;
}

class Entity {
public:
    long long id;
    int health;
    int armor;
    virtual int TakeDamage(int amount);
    virtual void Think(int ticks);
    virtual long long Describe(long long seed);
};

class Listener {
public:
    long long channel;
    virtual int OnEvent(int code, int value);
};

class Player : public Entity, public Listener {
public:
    int score;
    int TakeDamage(int amount) override;
    long long Describe(long long seed) override;
    int OnEvent(int code, int value) override;
};

NOINLINE int Entity::TakeDamage(int amount) {
    int left = amount - armor;
    if (left < 0) left = 0;
    health -= left;
    g_score = g_score + left;
    return health;
}

NOINLINE void Entity::Think(int ticks) {
    for (int i = 0; i < ticks; ++i) g_ticks = g_ticks + id * i;
}

NOINLINE long long Entity::Describe(long long seed) {
    g_ticks = seed ^ id;
    return seed * 31 + health;
}

NOINLINE int Listener::OnEvent(int code, int value) {
    g_score = code * value;
    return (int)channel + code;
}

NOINLINE int Player::TakeDamage(int amount) {
    if (score > 100) amount /= 2;
    int left = Entity::TakeDamage(amount);
    if (left <= 0) g_score = g_score - score;
    return left;
}

NOINLINE long long Player::Describe(long long seed) {
    return Entity::Describe(seed + score) ^ channel;
}

NOINLINE int Player::OnEvent(int code, int value) {
    score += code == 7 ? value : -value;
    return score;
}

static Player g_player;
static Entity g_entity;
static Listener g_listener;

extern "C" __declspec(dllexport) int RunFrame(int which, int amount) {
    Entity *target = which ? static_cast<Entity *>(&g_player) : &g_entity;
    Listener *listener = which ? static_cast<Listener *>(&g_player) : &g_listener;
    target->Think(amount);
    g_ticks = target->Describe(g_ticks);
    return target->TakeDamage(amount) + listener->OnEvent(which, amount);
}
