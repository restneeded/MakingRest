// Functions as IL2CPP makes them from C#: plain C functions that get the object first and a
// pointer about the method last. Nothing in the module names them. `il2cpp_methods` only
// tells the test where they are.
#define NOINLINE __attribute__((noinline))
#define EXPORT extern "C" __declspec(dllexport)

typedef unsigned long long u64;

struct Object {
    void *klass;
    void *monitor;
};

// Game.Entity
struct Entity : Object {
    int id;
    float health;
    Entity *target;
};

// Game.Player : Game.Entity
struct Player : Entity {
    int state;
    int lives;
    struct Pool *pool;
};

// Pool<object> and Pool<int>
struct Pool : Object {
    struct Array *items;
    int count;
};

struct Array : Object {
    void *bounds;
    u64 length;
    void *items[1];
};

// UI.Slot and Audio.Slot
struct UiSlot : Object {
    int index;
};
struct AudioSlot : Object {
    float volume;
};

struct PlayerStatics {
    Player *instance;
    int alive;
};
struct Class {
    char head[0xb8];
    PlayerStatics *statics;
};

EXPORT Class *player_class = 0;
EXPORT void *greeting = 0;
volatile int sink;

NOINLINE void Entity_TakeDamage(Entity *self, float amount, void *) {
    self->health -= amount;
    if (self->target) sink = self->target->id;
}

NOINLINE void Pool_Return(Pool *self, void *item, void *) {
    self->items->items[self->count] = item;
    self->count = self->count + 1;
}

NOINLINE void Log(void *text, void *) {
    sink = text != 0;
}

NOINLINE void Player_TakeDamage(Player *self, float amount, void *) {
    Entity_TakeDamage(self, amount * 0.5f, 0);
    if (self->health <= 0.0f) {
        self->state = 2;
        self->lives--;
        Pool_Return(self->pool, self, 0);
        player_class->statics->alive--;
        Log(greeting, 0);
    }
}

NOINLINE Player *Player_get_Instance(void *) {
    return player_class->statics->instance;
}

NOINLINE void UiSlot_Refresh(UiSlot *self, void *) {
    self->index += 3;
}

NOINLINE void AudioSlot_Refresh(AudioSlot *self, void *) {
    self->volume *= 0.25f;
}

// Several methods without a body are one function in a real game.
NOINLINE void Empty(void *, void *) {
    sink = 7;
}

EXPORT void *il2cpp_methods[] = {
    (void *)Entity_TakeDamage, (void *)Player_TakeDamage, (void *)Player_get_Instance,
    (void *)Pool_Return,       (void *)UiSlot_Refresh,    (void *)AudioSlot_Refresh,
    (void *)Empty,             (void *)Log,
};

extern "C" int _fltused = 0;
extern "C" int __stdcall _DllMainCRTStartup(void *, unsigned, void *) {
    return 1;
}