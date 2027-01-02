// Hooks the entry of one function and prints what each call starts with, one JSON object a line.
// `PLAN` is put before this: the address, the most hits to print and how long to stay at most.
// The helper that loads this has no way to say that a script could not start, so every failure is
// printed here too.

const TARGET = ptr(PLAN.address);
const GENERAL = [
  'rax', 'rcx', 'rdx', 'rbx', 'rsp', 'rbp', 'rsi', 'rdi',
  'r8', 'r9', 'r10', 'r11', 'r12', 'r13', 'r14', 'r15',
];
const VECTOR = GENERAL.map((_, index) => `xmm${index}`);
const HEX = Array.from({ length: 256 }, (_, byte) => byte.toString(16).padStart(2, '0'));
const PAGE = 0x1000;

let listener = null;
let original = '';
let ended = false;
let seen = 0;
let sent = 0;

function say(message) {
  send(['frida:stdout', JSON.stringify(message) + '\n']);
}

function hex(buffer) {
  const bytes = new Uint8Array(buffer);
  let text = '';
  for (let i = 0; i !== bytes.length; i++) text += HEX[bytes[i]];
  return text;
}

// All of the bytes, or none.
function read(address, length) {
  try {
    return hex(address.readByteArray(length));
  } catch (_) {
    return '';
  }
}

// Near the end of the stack only what is on its last page is there.
function readStack(rsp) {
  const onPage = PAGE - rsp.and(PAGE - 1).toUInt32();
  return read(rsp, PLAN.stack) || read(rsp, Math.min(onPage, PLAN.stack));
}

// The interceptor pushes the flags right below the word it pushes first, before anything of its
// own changes them. They are not in its context. Bit 1 is always set and the high ones never.
function readFlags(rsp) {
  const flags = rsp.sub(16).readU64();
  if (flags.and(2).equals(0) || !flags.shr(22).equals(0)) {
    throw new Error('the saved flags are not where this version of the interceptor puts them');
  }
  return flags.toNumber();
}

function capture(context, threadId) {
  say({
    t: 'hit',
    thread: threadId,
    rip: context.rip.toString(),
    general: GENERAL.map((name) => context[name].toString()),
    flags: readFlags(context.rsp),
    xmm: VECTOR.map((name) => hex(context[name])).join(''),
    stack: readStack(context.rsp),
  });
}

// Takes the hook out, and says so once the code is as it was.
function end() {
  if (ended) return;
  ended = true;
  if (listener !== null) listener.detach();
  confirm(50);
}

function confirm(tries) {
  Interceptor.flush();
  // Without an original there never was a hook.
  const restored = original === '' || read(TARGET, 16) === original;
  if (!restored && tries > 0) {
    setTimeout(confirm, 10, tries - 1);
    return;
  }
  say({ t: 'bye', seen, restored });
}

function fail(why, message) {
  say({ t: 'fail', why, message });
}

// Why the address is not the entry of a function that can be hooked, or null. Hooking rewrites
// the first bytes, which breaks code that is entered in the middle of them.
function objection() {
  const range = Process.findRangeByAddress(TARGET);
  if (range === null || range.protection.indexOf('x') === -1) return 'it is not executable code';
  const first = TARGET.readU8();
  // The interceptor would follow these and hook another function.
  if (first === 0xe9) return `it only jumps to ${TARGET.add(5).add(TARGET.add(1).readS32())}`;
  if (first === 0xeb) return `it only jumps to ${TARGET.add(2).add(TARGET.add(1).readS8())}`;
  if (first === 0xff && TARGET.add(1).readU8() === 0x25) {
    return `it only jumps to ${TARGET.add(6).add(TARGET.add(2).readS32()).readPointer()}`;
  }
  const inside = functionAround();
  if (inside === null || (inside.begin.equals(TARGET) && !inside.chained)) return null;
  return inside.chained
    ? 'it is a later part of a function'
    : `it is inside the function at ${inside.begin}`;
}

// What the unwind data of the module says about the address. Leaf functions have none.
function functionAround() {
  const module = Process.findModuleByAddress(TARGET);
  if (module === null) return null;
  try {
    const base = module.base;
    const headers = base.add(base.add(0x3c).readU32());
    const directory = headers.add(0x18 + 0x70 + 3 * 8);
    const table = base.add(directory.readU32());
    const rva = TARGET.sub(base).toUInt32();
    let low = 0;
    let high = Math.floor(directory.add(4).readU32() / 12);
    while (low < high) {
      const middle = (low + high) >>> 1;
      const entry = table.add(middle * 12);
      const begin = entry.readU32();
      if (rva < begin) {
        high = middle;
      } else if (rva >= entry.add(4).readU32()) {
        low = middle + 1;
      } else {
        const unwind = base.add(entry.add(8).readU32());
        return { begin: base.add(begin), chained: ((unwind.readU8() >> 3) & 4) !== 0 };
      }
    }
  } catch (_) {
    // The headers may be wiped. Then there is nothing to check against.
  }
  return null;
}

function start() {
  const why = objection();
  if (why !== null) {
    fail('entry', why);
    return;
  }
  // The code has to be read before the hook is in it.
  original = read(TARGET, 16);
  const before = read(TARGET.sub(15), 15);
  listener = Interceptor.attach(TARGET, {
    onEnter() {
      if (ended) return;
      seen++;
      if (sent >= PLAN.hits) return;
      sent++;
      try {
        capture(this.context, this.threadId);
      } catch (error) {
        fail('capture', error.message);
        sent = PLAN.hits;
      }
      if (sent === PLAN.hits) setTimeout(end, 0);
    },
  });
  Interceptor.flush();
  // For when nobody is left to end this.
  setTimeout(end, PLAN.lifetime);
  say({ t: 'ready', before, after: original });
}

rpc.exports = {
  onFridaStdin() {
    end();
  },
};

try {
  start();
} catch (error) {
  fail('attach', error.message);
}
