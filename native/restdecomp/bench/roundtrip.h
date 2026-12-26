// What the C of `restdecomp` needs to compile. Used by roundtrip.py only.
#pragma once
#include <intrin.h>
#include <immintrin.h>
#include <cmath>
using std::fabs;
#include <string.h>
#include <type_traits>

typedef unsigned char u8; typedef unsigned short u16; typedef unsigned int u32; typedef unsigned long long u64;
typedef signed char i8; typedef short i16; typedef int i32; typedef long long i64;
typedef float f32; typedef double f64;

extern u64 image_base;
inline void fast_fail(u64 reason) { *(volatile u64*)0 = reason; }
#define _ReturnAddress() ((u64)(_ReturnAddress)())
u64 through(u64 f);     // calls `f` with leftovers in the registers that hold no argument

template <class T, class F> T bits(F f) { T t{}; memcpy(&t, &f, sizeof(T) < sizeof(F) ? sizeof(T) : sizeof(F)); return t; }

struct Float;
// Not aligned, as `movups` reads it.
struct v128 {
    u64 d[2];
    v128() {}
    v128(Float x);
    v128(__m128i x) { _mm_storeu_si128((__m128i*)d, x); }
    v128(__m128 x) : v128(_mm_castps_si128(x)) {}
    v128(__m128d x) : v128(_mm_castpd_si128(x)) {}
    v128(f32 x) : v128(_mm_castps_si128(_mm_set_ss(x))) {}
    v128(f64 x) : v128(_mm_castpd_si128(_mm_set_sd(x))) {}
    template <class T, class = typename std::enable_if<std::is_integral<T>::value>::type>
    v128(T x) : v128(_mm_set_epi64x(0, (i64)(typename std::make_unsigned<T>::type)x)) {}
    operator __m128i() const { return _mm_loadu_si128((const __m128i*)d); }
    operator __m128() const { return _mm_castsi128_ps(*this); }
    operator __m128d() const { return _mm_castsi128_pd(*this); }
};
inline v128 operator&(v128 a, v128 b) { return _mm_and_si128((__m128i)a, (__m128i)b); }
inline v128 operator|(v128 a, v128 b) { return _mm_or_si128((__m128i)a, (__m128i)b); }
inline v128 operator^(v128 a, v128 b) { return _mm_xor_si128((__m128i)a, (__m128i)b); }
inline v128 operator~(v128 a) { return _mm_xor_si128((__m128i)a, _mm_set1_epi32(-1)); }
inline v128 splat_u64(u64 x) { return _mm_set1_epi64x((i64)x); }

template <class T> f32 low_f32(T x) { return bits<f32>(x); }
template <class T> f64 low_f64(T x) { return bits<f64>(x); }
template <class T> u64 low_u64(T x) { return bits<u64>(x); }
template <class T> u32 low_u32(T x) { return bits<u32>(x); }
template <class T> u16 low_u16(T x) { return bits<u16>(x); }
template <class T> u8 low_u8(T x) { return bits<u8>(x); }
inline u64 high64(v128 x) { return (u64)_mm_extract_epi64((__m128i)x, 1); }
template <class T> f32 as_f32(T x) { return bits<f32>(x); }
template <class T> f64 as_f64(T x) { return bits<f64>(x); }
template <class T> u64 as_u64(T x) { return bits<u64>(x); }
template <class T> u32 as_u32(T x) { return bits<u32>(x); }
inline v128 as_v128(v128 x) { return x; }
inline v128 zext128(v128 x) { return x; }
template <class T> u64 zext64(T x) { return bits<u64>(x); }
template <class T, class L> T with_low(T a, L b) { memcpy(&a, &b, sizeof(L)); return a; }
template <class T, class L> auto with_low8(T a, L b) { return with_low(a, (u8)b); }
template <class T, class L> auto with_low16(T a, L b) { return with_low(a, (u16)b); }
inline u32 bits32(f32 x) { return bits<u32>(x); }
template <class L> u32 bits32(L x) { return (u32)x; }
inline u64 bits64(f64 x) { return bits<u64>(x); }
template <class L> u64 bits64(L x) { return (u64)x; }
template <class T, class L> auto with_low32(T a, L b) { return with_low(a, bits32(b)); }
template <class L> v128 with_low32(int a, L b) { return with_low(v128(a), bits32(b)); }
template <class T, class L> v128 with_low64(T a, L b) { return with_low(v128(a), bits64(b)); }

// Calls: the types of the arguments say which registers they go in.
struct Float { __m128 v; operator f32() const { return _mm_cvtss_f32(v); } operator f64() const { return _mm_cvtsd_f64(_mm_castps_pd(v)); } };
inline v128::v128(Float x) : v128(x.v) {}
// An integer fills its register or stack slot, as the callee may want a pointer.
template <class T, bool I = std::is_integral<T>::value> struct Pass { typedef T type; static T of(T x) { return x; } };
template <class T> struct Pass<T, true> { typedef u64 type; static u64 of(T x) { return (u64)x; } };
template <> struct Pass<v128, false> { typedef __m128 type; static __m128 of(v128 x) { return x; } };
template <> struct Pass<Float, false> { typedef f64 type; static f64 of(Float x) { return x; } };
template <class... A> struct Vector { static const bool value = false; };
template <class H, class... A> struct Vector<H, A...> { static const bool value = std::is_same<H, v128>::value || Vector<A...>::value; };
template <class R, bool V> struct Go { template <class... A> static R at(u64 f, A... a) { return ((R(*)(typename Pass<A>::type...))f)(Pass<A>::of(a)...); } };
template <class R> struct Go<R, true> { template <class... A> static R at(u64 f, A... a) { return ((R(__vectorcall*)(typename Pass<A>::type...))f)(Pass<A>::of(a)...); } };
struct Fn { u64 f; template <class... A> u64 operator()(A... a) const { return Go<u64, Vector<A...>::value>::at(through(f), a...); } operator u64() const { return f; } };
struct FloatFn { u64 f; template <class... A> Float operator()(A... a) const { return Float{Go<__m128, Vector<A...>::value>::at(through(f), a...)}; } };
#define FN(rva) Fn{image_base + rva}
#define FLOAT_FN(rva) FloatFn{image_base + rva}
#define IMP(rva) Fn{*(u64*)(image_base + rva)}
#define FLOAT_IMP(rva) FloatFn{*(u64*)(image_base + rva)}

// Integers
template <class T> auto un(T x) { return (typename std::make_unsigned<T>::type)x; }
template <class T, class N> auto rol(T x, N n) { auto v = un(x); int b = sizeof(T) * 8, k = (int)n & (b - 1); return (decltype(v))(k ? (v << k) | (v >> (b - k)) : v); }
template <class T, class N> auto ror(T x, N n) { return rol(x, sizeof(T) * 8 - ((int)n & (sizeof(T) * 8 - 1))); }
inline u32 shld(u32 a, u32 b, int n) { n &= 31; return n ? (a << n) | (b >> (32 - n)) : a; }
inline u64 shld(u64 a, u64 b, int n) { return __shiftleft128(b, a, (u8)n); }
inline u32 shrd(u32 a, u32 b, int n) { n &= 31; return n ? (a >> n) | (b << (32 - n)) : a; }
inline u64 shrd(u64 a, u64 b, int n) { return __shiftright128(a, b, (u8)n); }
inline u64 mulhi_u64(u64 a, u64 b) { return __umulh(a, b); }
inline i64 mulhi_i64(i64 a, i64 b) { return __mulh(a, b); }
inline u32 mulhi_u32(u32 a, u32 b) { return (u32)((u64)a * b >> 32); }
inline i32 mulhi_i32(i32 a, i32 b) { return (i32)((i64)a * b >> 32); }
inline bool mul_overflows_u64(u64 a, u64 b) { return __umulh(a, b) != 0; }
inline bool mul_overflows_u32(u32 a, u32 b) { return mulhi_u32(a, b) != 0; }
inline bool mul_overflows_i64(i64 a, i64 b) { return __mulh(a, b) != (i64)((u64)a * (u64)b) >> 63; }
inline bool mul_overflows_i32(i32 a, i32 b) { return (i64)a * b != (i32)((u32)a * (u32)b); }
inline i32 div_wide_i32(i32 h, u32 l, i32 d) { return (i32)((i64)((u64)(u32)h << 32 | l) / d); }
inline i32 mod_wide_i32(i32 h, u32 l, i32 d) { return (i32)((i64)((u64)(u32)h << 32 | l) % d); }
inline u32 div_wide_u32(u32 h, u32 l, u32 d) { return (u32)(((u64)h << 32 | l) / d); }
inline u32 mod_wide_u32(u32 h, u32 l, u32 d) { return (u32)(((u64)h << 32 | l) % d); }
inline u64 div_wide_u64(u64 h, u64 l, u64 d) { u64 r; return _udiv128(h, l, d, &r); }
inline u64 mod_wide_u64(u64 h, u64 l, u64 d) { u64 r; _udiv128(h, l, d, &r); return r; }
inline i64 div_wide_i64(i64 h, i64 l, i64 d) { i64 r; return _div128(h, l, d, &r); }
inline i64 mod_wide_i64(i64 h, i64 l, i64 d) { i64 r; _div128(h, l, d, &r); return r; }
inline bool parity_even(u8 x) { return !(__popcnt(x) & 1); }
template <class T> auto bsr(T x) { unsigned long k = 0; if (sizeof(T) == 8) _BitScanReverse64(&k, (u64)x); else _BitScanReverse(&k, (u32)un(x)); return (typename std::make_unsigned<T>::type)k; }
template <class T> auto bsf(T x) { unsigned long k = 0; if (sizeof(T) == 8) _BitScanForward64(&k, (u64)x); else _BitScanForward(&k, (u32)un(x)); return (typename std::make_unsigned<T>::type)k; }
inline u32 bswap(u32 x) { return _byteswap_ulong(x); }
inline u32 bswap(i32 x) { return _byteswap_ulong(x); }
inline u64 bswap(u64 x) { return _byteswap_uint64(x); }
inline u64 bswap(i64 x) { return _byteswap_uint64(x); }
template <class T> auto popcnt(T x) { return (typename std::make_unsigned<T>::type)__popcnt64(un(x)); }
inline bool add_carries(u64 a, u64 b, u64 c) { return a + b < a || a + b + c < c; }
inline bool sub_borrows(u64 a, u64 b, u64 c) { return a < b || a - b < c; }

// Memory: the pointer says how much of it.
#define LOCKED(bits) \
template <class T, class V> T _InterlockedExchangeAdd##bits(T* t, V v) { T o = *t; *t = (T)(o + (T)v); return o; } \
template <class T, class V> T _InterlockedExchange##bits(T* t, V v) { T o = *t; *t = (T)v; return o; } \
template <class T, class V, class W> T _InterlockedCompareExchange##bits(T* t, V v, W want) { T o = *t; *t = o == (T)want ? (T)v : o; return o; } \
template <class T> T _InterlockedIncrement##bits(T* t) { return *t = (T)(*t + 1); } \
template <class T> T _InterlockedDecrement##bits(T* t) { return *t = (T)(*t - 1); }
LOCKED() LOCKED(8) LOCKED(16) LOCKED(64)
template <class T, class V> T atomic_add(T* t, V v) { return *t = (T)(*t + (T)v); }
template <class T, class V> T atomic_sub(T* t, V v) { return *t = (T)(*t - (T)v); }
template <class T, class V> T atomic_and(T* t, V v) { return *t = (T)(*t & (T)v); }
template <class T, class V> T atomic_or(T* t, V v) { return *t = (T)(*t | (T)v); }
template <class T, class V> T atomic_xor(T* t, V v) { return *t = (T)(*t ^ (T)v); }
inline v128 atomic_cmpxchg16b(v128* t, u64 high, u64 low, u64 want_high, u64 want_low) { v128 o = *t; if (o.d[0] == want_low && o.d[1] == want_high) { t->d[0] = low; t->d[1] = high; } return o; }
inline void memcpy(u64 a, u64 b, u64 n) { __movsb((u8*)a, (const u8*)b, n); }
inline void memset(u64 a, int v, u64 n) { __stosb((u8*)a, (u8)v, n); }
inline void fill_u16(u64 a, u64 v, u64 n) { __stosw((u16*)a, (u16)v, n); }
inline void fill_u32(u64 a, u64 v, u64 n) { __stosd((unsigned long*)a, (u32)v, n); }
inline void fill_u64(u64 a, u64 v, u64 n) { __stosq((u64*)a, v, n); }

// Floats
inline f32 (sqrtf)(f32);
inline f64 ssemin(f64 a, f64 b) { return _mm_cvtsd_f64(_mm_min_sd(_mm_set_sd(a), _mm_set_sd(b))); }
inline f32 ssemin(f32 a, f32 b) { return _mm_cvtss_f32(_mm_min_ss(_mm_set_ss(a), _mm_set_ss(b))); }
inline f64 ssemax(f64 a, f64 b) { return _mm_cvtsd_f64(_mm_max_sd(_mm_set_sd(a), _mm_set_sd(b))); }
inline f32 ssemax(f32 a, f32 b) { return _mm_cvtss_f32(_mm_max_ss(_mm_set_ss(a), _mm_set_ss(b))); }
#define min ssemin
#define max ssemax

#define TWO(name, call) inline v128 name(v128 a, v128 b) { return call(a, b); }
#define ONE(name, call) inline v128 name(v128 a) { return call(a); }
#define BY(name, reg, imm) inline v128 name(v128 a, v128 n) { return reg(a, n); }
#define PS_PD(op, i) TWO(op##ps, _mm_##i##_ps) TWO(op##pd, _mm_##i##_pd)
PS_PD(add, add) PS_PD(sub, sub) PS_PD(mul, mul) PS_PD(div, div) PS_PD(min, min) PS_PD(max, max) PS_PD(hadd, hadd) PS_PD(hsub, hsub) PS_PD(addsub, addsub)
PS_PD(unpckl, unpacklo) PS_PD(unpckh, unpackhi) PS_PD(cmpeq, cmpeq) PS_PD(cmplt, cmplt) PS_PD(cmple, cmple) PS_PD(cmpunord, cmpunord) PS_PD(cmpneq, cmpneq) PS_PD(cmpnlt, cmpnlt) PS_PD(cmpnle, cmpnle) PS_PD(cmpord, cmpord)
#define CMP1(op) inline v128 cmp##op##ss(v128 a, v128 b) { return _mm_cmp##op##_ss(a, b); } inline v128 cmp##op##sd(v128 a, v128 b) { return _mm_cmp##op##_sd(a, b); }
CMP1(eq) CMP1(lt) CMP1(le) CMP1(neq) CMP1(nlt) CMP1(nle) CMP1(unord) CMP1(ord)
ONE(sqrtps, _mm_sqrt_ps) ONE(sqrtpd, _mm_sqrt_pd) ONE(rcpps, _mm_rcp_ps) ONE(rsqrtps, _mm_rsqrt_ps) ONE(rcpss, _mm_rcp_ss) ONE(rsqrtss, _mm_rsqrt_ss)
ONE(cvtps2pd, _mm_cvtps_pd) ONE(cvtpd2ps, _mm_cvtpd_ps) ONE(cvtdq2ps, _mm_cvtepi32_ps) ONE(cvtdq2pd, _mm_cvtepi32_pd) ONE(cvttps2dq, _mm_cvttps_epi32) ONE(cvtps2dq, _mm_cvtps_epi32) ONE(cvttpd2dq, _mm_cvttpd_epi32) ONE(cvtpd2dq, _mm_cvtpd_epi32)
TWO(movlhps, _mm_movelh_ps) TWO(movhlps, _mm_movehl_ps)
inline v128 movhpd(v128 a, v128 b) { return _mm_unpacklo_epi64(a, b); }
inline v128 movhps(v128 a, v128 b) { return _mm_unpacklo_epi64(a, b); }
inline v128 movlpd(v128 a, v128 b) { return with_low(a, low_u64(b)); }
inline v128 movlps(v128 a, v128 b) { return with_low(a, low_u64(b)); }
#define EPI(name, call) TWO(p##name, _mm_##call)
EPI(addb, add_epi8) EPI(addw, add_epi16) EPI(addd, add_epi32) EPI(addq, add_epi64) EPI(subb, sub_epi8) EPI(subw, sub_epi16) EPI(subd, sub_epi32) EPI(subq, sub_epi64)
EPI(addusb, adds_epu8) EPI(addsb, adds_epi8) EPI(addusw, adds_epu16) EPI(addsw, adds_epi16) EPI(subusb, subs_epu8) EPI(subsb, subs_epi8) EPI(subusw, subs_epu16) EPI(subsw, subs_epi16)
EPI(maddwd, madd_epi16) EPI(maddubsw, maddubs_epi16) EPI(mullw, mullo_epi16) EPI(mulhw, mulhi_epi16) EPI(mulhuw, mulhi_epu16) EPI(mulld, mullo_epi32) EPI(muludq, mul_epu32) EPI(muldq, mul_epi32) EPI(avgb, avg_epu8) EPI(avgw, avg_epu16) EPI(sadbw, sad_epu8)
EPI(minub, min_epu8) EPI(maxub, max_epu8) EPI(minsw, min_epi16) EPI(maxsw, max_epi16) EPI(minsd, min_epi32) EPI(maxsd, max_epi32) EPI(minud, min_epu32) EPI(maxud, max_epu32)
EPI(cmpeqb, cmpeq_epi8) EPI(cmpeqw, cmpeq_epi16) EPI(cmpeqd, cmpeq_epi32) EPI(cmpeqq, cmpeq_epi64) EPI(cmpgtb, cmpgt_epi8) EPI(cmpgtw, cmpgt_epi16) EPI(cmpgtd, cmpgt_epi32) EPI(cmpgtq, cmpgt_epi64)
EPI(unpcklbw, unpacklo_epi8) EPI(unpcklwd, unpacklo_epi16) EPI(unpckldq, unpacklo_epi32) EPI(unpcklqdq, unpacklo_epi64) EPI(unpckhbw, unpackhi_epi8) EPI(unpckhwd, unpackhi_epi16) EPI(unpckhdq, unpackhi_epi32) EPI(unpckhqdq, unpackhi_epi64)
TWO(packssdw, _mm_packs_epi32) TWO(packsswb, _mm_packs_epi16) TWO(packuswb, _mm_packus_epi16) TWO(packusdw, _mm_packus_epi32) EPI(shufb, shuffle_epi8) EPI(haddd, hadd_epi32) EPI(haddw, hadd_epi16) EPI(haddsw, hadds_epi16)
EPI(sllw, sll_epi16) EPI(slld, sll_epi32) EPI(sllq, sll_epi64) EPI(srlw, srl_epi16) EPI(srld, srl_epi32) EPI(srlq, srl_epi64) EPI(sraw, sra_epi16) EPI(srad, sra_epi32)
#define IMM(name, call) template <int N> v128 name##_(v128 a) { return call(a, N); }
IMM(psrldq, _mm_srli_si128) IMM(pslldq, _mm_slli_si128) IMM(pshufd, _mm_shuffle_epi32) IMM(pshuflw, _mm_shufflelo_epi16) IMM(pshufhw, _mm_shufflehi_epi16)
#define IMM2(name, call) template <int N> v128 name##_(v128 a, v128 b) { return call(a, b, N); }
IMM2(shufps, _mm_shuffle_ps) IMM2(shufpd, _mm_shuffle_pd) IMM2(dpps, _mm_dp_ps) IMM2(dppd, _mm_dp_pd) IMM2(blendps, _mm_blend_ps) IMM2(blendpd, _mm_blend_pd) IMM2(palignr, _mm_alignr_epi8) IMM2(insertps, _mm_insert_ps) IMM2(pblendw, _mm_blend_epi16)
inline v128 blendvps(v128 a, v128 b, v128 m) { return _mm_blendv_ps(a, b, m); }
inline v128 blendvpd(v128 a, v128 b, v128 m) { return _mm_blendv_pd(a, b, m); }
inline v128 pblendvb(v128 a, v128 b, v128 m) { return _mm_blendv_epi8(a, b, m); }
inline u32 movmskps(v128 a) { return _mm_movemask_ps(a); }
inline u32 movmskpd(v128 a) { return _mm_movemask_pd(a); }
inline u32 pmovmskb(v128 a) { return _mm_movemask_epi8(a); }
EPI(signb, sign_epi8) EPI(signw, sign_epi16) EPI(signd, sign_epi32)
ONE(pabsb, _mm_abs_epi8) ONE(pabsw, _mm_abs_epi16) ONE(pabsd, _mm_abs_epi32)
template <class N> u64 pextrq(v128 a, N n) { return a.d[n & 1]; }
template <class N> u32 pextrd(v128 a, N n) { return ((u32*)a.d)[n & 3]; }
template <class N> u32 pextrw(v128 a, N n) { return ((u16*)a.d)[n & 7]; }
template <class N> u32 pextrb(v128 a, N n) { return ((u8*)a.d)[n & 15]; }
template <class V, class N> v128 pinsrq(v128 a, V v, N n) { a.d[n & 1] = (u64)v; return a; }
template <class V, class N> v128 pinsrd(v128 a, V v, N n) { ((u32*)a.d)[n & 3] = (u32)v; return a; }
template <class V, class N> v128 pinsrw(v128 a, V v, N n) { ((u16*)a.d)[n & 7] = (u16)v; return a; }
template <class V, class N> v128 pinsrb(v128 a, V v, N n) { ((u8*)a.d)[n & 15] = (u8)v; return a; }
