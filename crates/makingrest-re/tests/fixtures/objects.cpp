// A small game-like module for the live C++ object tests. The same source is built for the
// Microsoft ABI (x64 and x86) and the Itanium ABI (GCC and Clang, 32 and 64 bit), then
// stripped, so only RTTI and vtables say anything about classes.
#define NOINLINE __attribute__((noinline))
#ifdef _WIN32
#define EXPORT extern "C" __declspec(dllexport)
#else
#define EXPORT extern "C" __attribute__((visibility("default")))
#endif
typedef decltype(sizeof(0)) size_type;

#ifndef SECOND_UNIT
static volatile size_type g_freed;
NOINLINE void operator delete(void *place) noexcept { g_freed = g_freed + (size_type)place; }
NOINLINE void operator delete(void *place, size_type size) noexcept {
    g_freed = g_freed + (size_type)place + size;
}
inline void *operator new(size_type, void *place) noexcept { return place; }
alignas(16) static char g_heap[4096];
static volatile size_type g_used;
NOINLINE void *operator new(size_type size) {
    void *place = g_heap + g_used;
    g_used = g_used + ((size + 15) & ~size_type(15));
    return place;
}

#ifdef _WIN32
extern "C" int __stdcall _DllMainCRTStartup(void *, unsigned long, void *) { return 1; }
#endif
#ifdef _MSC_VER
extern "C" int _fltused = 0;
extern "C" int _purecall() { return 0; }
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
// Uses the descriptor of type_info itself, which Ghidra looks for first.
class RuntimeType : public type_info {
public:
    ~RuntimeType();
};
RuntimeType::~RuntimeType() {}
type_info::~type_info() {}
EXPORT RuntimeType runtime_type;
RuntimeType runtime_type;
#else
extern "C" void __cxa_pure_virtual() {}
#ifndef DYNAMIC_RUNTIME
// What a statically linked libstdc++ or libc++abi contributes: the classes whose vtables
// every typeinfo object points at.
namespace std {
class type_info {
public:
    virtual ~type_info();
    const char *name;
};
type_info::~type_info() {}
} // namespace std
namespace __cxxabiv1 {
class __class_type_info : public std::type_info {
public:
    ~__class_type_info() override;
};
class __si_class_type_info : public __class_type_info {
public:
    ~__si_class_type_info() override;
};
class __vmi_class_type_info : public __class_type_info {
public:
    ~__vmi_class_type_info() override;
};
__class_type_info::~__class_type_info() {}
__si_class_type_info::~__si_class_type_info() {}
__vmi_class_type_info::~__vmi_class_type_info() {}
} // namespace __cxxabiv1
#endif
#endif

extern "C" {
volatile long long g_ticks;
volatile int g_score;
volatile float g_scale;
}

struct Box {
    long long low, high, extra;
};

namespace Game {

class Entity {
public:
    long long id;
    int health;
    int armor;
    float speed;
    short team;
    Entity *next;
    Entity(int start);
    constexpr Entity() : id(0), health(0), armor(0), speed(0), team(0), next(nullptr) {}
    virtual int TakeDamage(int amount);
    virtual void Think(int ticks);
    virtual float Move(float delta);
    virtual Box Bounds(int margin);
    virtual int Kind();
};

class Listener {
public:
    int channel;
    constexpr Listener() : channel(0) {}
    virtual int OnEvent(int code, int value);
};

class Player : public Entity, public Listener {
public:
    int score;
    constexpr Player() : score(0) {}
    int TakeDamage(int amount) override;
    float Move(float delta) override;
    int OnEvent(int code, int value) override;
};

class Monster : public Entity {
public:
    int rage;
    Monster(int start);
    int TakeDamage(int amount) override;
};

#ifdef _M_IX86
// As COM does it: `this` is an ordinary stack argument, whatever ECX holds.
class Component {
public:
    int count;
    constexpr Component() : count(0) {}
    virtual int __stdcall AddRef(int by);
};
NOINLINE int __stdcall Component::AddRef(int by) {
    count += by;
    return count;
}
#endif

NOINLINE int Entity::TakeDamage(int amount) {
    int left = amount - armor;
    if (left < 0) left = 0;
    health -= left;
    g_score = g_score + left;
    return health;
}

NOINLINE void Entity::Think(int ticks) {
    for (int i = 0; i < ticks; ++i) g_ticks = g_ticks + id * i;
    if (next) next->Think(ticks - team);
}

NOINLINE float Entity::Move(float delta) {
    speed = speed + delta;
    g_scale = speed;
    return speed * 0.5f;
}

// Returned through a hidden pointer, which the Itanium ABI passes before `this`.
NOINLINE Box Entity::Bounds(int margin) {
    Box box;
    box.low = id - margin;
    box.high = id + margin;
    box.extra = health;
    return box;
}

NOINLINE int Entity::Kind() { return 3; }

NOINLINE int Listener::OnEvent(int code, int value) {
    g_score = code * value;
    return channel + code;
}

NOINLINE int Player::TakeDamage(int amount) {
    if (score > 100) amount /= 2;
    int left = Entity::TakeDamage(amount);
    if (left <= 0) g_score = g_score - score;
    // Dispatched through the table: a class derived from Player may override it.
    Think(left);
    return left;
}

NOINLINE float Player::Move(float delta) { return Entity::Move(delta * (float)score); }

NOINLINE int Player::OnEvent(int code, int value) {
    score += code == 7 ? value : -value;
    return score + channel;
}

NOINLINE Entity::Entity(int start) : id(start), health(100), armor(start / 4), next(nullptr) {}

NOINLINE Monster::Monster(int start) : Entity(start), rage(start * 3) {}

NOINLINE int Monster::TakeDamage(int amount) {
    rage += amount;
    return rage;
}

// Only gets objects that are being destroyed, each with the table of the class whose turn it
// is. All of them share `Reload`.
class Weapon;
NOINLINE static void Report(Weapon *weapon);

// Three levels, so that the constructor of the middle one is called where only it can be.
class Weapon {
public:
    int ammo;
    Weapon(int start);
    virtual ~Weapon();
    virtual int Fire(int count);
    virtual int Reload(int count);
};

class Laser : public Weapon {
public:
    int heat;
    Laser(int start);
    ~Laser() override;
    int Fire(int count) override;
};

class Cannon : public Laser {
public:
    int shells;
    Cannon(int start);
    ~Cannon() override;
    int Fire(int count) override;
};

NOINLINE static void Report(Weapon *weapon) { g_score = g_score + weapon->Reload(3); }

NOINLINE Weapon::Weapon(int start) : ammo(start) { g_score = g_score + 1; }
// Hands itself on, or a compiler would leave out storing the table.
NOINLINE Weapon::~Weapon() { Report(this); }
NOINLINE int Weapon::Fire(int count) {
    ammo -= count;
    g_score = g_score - count;
    return ammo;
}
NOINLINE int Weapon::Reload(int count) {
    ammo += count * 2;
    g_score = g_score + 1;
    return ammo;
}

NOINLINE Laser::Laser(int start) : Weapon(start * 2), heat(start) {}
NOINLINE Laser::~Laser() { Report(this); }
NOINLINE int Laser::Fire(int count) {
    heat += count * 3;
    return heat - ammo;
}

NOINLINE Cannon::Cannon(int start) : Laser(start + 5), shells(start) {}
NOINLINE Cannon::~Cannon() { Report(this); }
NOINLINE int Cannon::Fire(int count) {
    shells -= count;
    return shells * heat;
}

// Not a class with a table, though its constructor stores one once it is inlined: nothing
// tells it from a constructor of `Turret`, so it must not get that name.
class Turret {
public:
    int angle;
    inline Turret(int start) : angle(start) {}
    virtual int Turn(int by);
};
NOINLINE int Turret::Turn(int by) {
    angle += by;
    return angle;
}
struct Mount {
    Turret turret;
    int height;
    Mount(int start);
};
NOINLINE Mount::Mount(int start) : turret(start), height(start * 7) {}

} // namespace Game

// Statically built: the image holds the pointer to the table.
static Game::Player g_player;
static Game::Entity g_entity;
static Game::Listener g_listener;
// Built when a level loads: only its constructor ever stores the pointer to the table.
alignas(Game::Monster) static char g_monster[sizeof(Game::Monster)];
EXPORT void LoadMonster(int start) { new (g_monster) Game::Monster(start); }
#ifdef _M_IX86
static Game::Component g_component;
EXPORT int Retain(Game::Component *which, int by) {
    return (which ? which : &g_component)->AddRef(by);
}
#endif

EXPORT int RunFrame(int which, int amount) {
    Game::Entity *target = which ? static_cast<Game::Entity *>(&g_player) : &g_entity;
    Game::Listener *listener = which ? static_cast<Game::Listener *>(&g_player) : &g_listener;
    target->Think(amount);
    g_scale = target->Move((float)amount);
    return target->TakeDamage(amount) + listener->OnEvent(which, amount);
}

// Both objects inherit `Think`, so the target is one function whichever is picked.
EXPORT void RunMonster(int which, int amount) {
    Game::Entity *target = which ? reinterpret_cast<Game::Entity *>(g_monster) : &g_entity;
    target->Think(amount);
    g_score = target->TakeDamage(amount);
}

// Any class may arrive here, so no target can be named.
EXPORT int RunAny(Game::Entity *target, int amount) { return target->TakeDamage(amount); }

// The class is known from the constructor, on the heap and until it is deleted.
EXPORT int FireHeap(int start) {
    Game::Weapon *weapon = new Game::Cannon(start);
    int left = weapon->Fire(start);
    left += weapon->Reload(left);
    delete weapon;
    return left;
}

// The caller only sees the pointer this returns.
NOINLINE static Game::Weapon *MakeLaser(int start) {
    Game::Weapon *made = new Game::Laser(start);
    made->ammo = start * 5;
    return made;
}
EXPORT int FireMade(int start) { return MakeLaser(start)->Fire(start) + 1; }

// Every caller gives it a `Laser`: one from the heap, one from a function, one static.
NOINLINE static int Shoot(Game::Weapon *weapon, int count) {
    int left = weapon->Fire(count);
    return left * weapon->ammo;
}
EXPORT int ShootNew(int count) { return Shoot(new Game::Laser(count), count) + 2; }
EXPORT int ShootMade(int count) { return Shoot(MakeLaser(count), count + 1) + 3; }

// Callers give it two classes, which share `Reload` but not `Fire`.
NOINLINE static int Service(Game::Weapon *weapon, int count) {
    int left = weapon->Reload(count);
    return left + weapon->Fire(count);
}
EXPORT int ServiceLaser(int count) { return Service(new Game::Laser(count), count) + 4; }
EXPORT int ServiceCannon(int count) { return Service(new Game::Cannon(count), count) + 5; }

// Looks as if it only gets a `Laser`, but its address is known outside.
NOINLINE static int Hooked(Game::Weapon *weapon, int count) {
    int left = weapon->Fire(count);
    return left - weapon->ammo;
}
EXPORT int (*g_hook)(Game::Weapon *, int);
int (*g_hook)(Game::Weapon *, int) = Hooked;
EXPORT int CallHooked(int count) { return Hooked(new Game::Laser(count), count) + 6; }

EXPORT int TurnMount(int by) {
    Game::Mount *mount = new Game::Mount(by);
    Game::Turret *turret = &mount->turret;
    return turret->Turn(by) + mount->height;
}
#endif // SECOND_UNIT

// This file is linked in twice, so there are two unrelated classes of this name, and
// nothing may be claimed for either.
namespace {
class Widget {
public:
    int value;
    constexpr Widget() : value(0) {}
    virtual NOINLINE int Draw(int by) {
#ifdef SECOND_UNIT
        value -= by;
#else
        value += by;
#endif
        return value;
    }
};
} // namespace
static Widget g_widget;
#ifdef SECOND_UNIT
#define DrawWidget DrawSecondWidget
#endif
EXPORT int DrawWidget(int first, int by) {
    static Widget other;
    return (first ? &g_widget : &other)->Draw(by);
}
