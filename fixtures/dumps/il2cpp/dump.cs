// Image 0: mscorlib.dll - 0
// Image 1: Assembly-CSharp.dll - 3
// Image 2: Plugin.dll - 17

// Namespace: System
public sealed class String // TypeDefIndex: 0
{
	// Fields
	private int m_stringLength; // 0x10
	private char m_firstChar; // 0x14
}

// Namespace: System
public class Object // TypeDefIndex: 1
{}

// Namespace: System
public interface IDisposable // TypeDefIndex: 2
{
	// Methods

	// RVA: -1 Offset: -1 Slot: 0
	public abstract void Dispose();
}

// Namespace: Game
public class Entity : IDisposable // TypeDefIndex: 3
{
	// Fields
	protected int id; // 0x10
	private bool dirty; // 0x14
	private static Entity first; // 0x0

	// Methods

	// RVA: 0x1000 Offset: 0x400 VA: 0x180001000
	public virtual void Hit(float amount) { }

	// RVA: 0x1100 Offset: 0x500 VA: 0x180001100
	public void Dispose() { }
}

// Namespace: Game
public class Player : Entity, IDisposable // TypeDefIndex: 4
{
	// Fields
	private bool dirty; // 0x18
	private Player.State state; // 0x1C
	private Slot slot; // 0x20
	public Pool<int, Player.Stats> stats; // 0x28
	private static Player instance; // 0x0
	public static int alive; // 0x8
	[ThreadStatic]
	private static int scratch; // 0xFFFFFFFF
	private const string Tag = "Player // {";

	// Properties
	public int Alive { get; }

	// Methods

	// RVA: 0x1200 Offset: 0x600 VA: 0x180001200 Slot: 4
	public override void Hit(float amount) { }

	// RVA: 0x1300 Offset: 0x700 VA: 0x180001300
	public void Hit(float amount, Player.Stats by) { }

	// RVA: 0x1100 Offset: 0x500 VA: 0x180001100
	private void OnDisable() { }

	// RVA: 0x1400 Offset: 0x800 VA: 0x180001400
	public static bool TryFind([Out] ref Player found, string name) { }

	// RVA: 0x1500 Offset: 0x900 VA: 0x180001500
	private void Unclear(Missing what) { }
}

// Namespace: 
public enum Player.State // TypeDefIndex: 5
{
	// Fields
	public byte value__; // 0x0
	public const Player.State Idle = 0;
	public const Player.State Dead = 7;
}

// Namespace: 
[Serializable]
public struct Player.Stats // TypeDefIndex: 6
{
	// Fields
	public long score; // 0x0
	public byte rank; // 0x8
}

// Namespace: Game
public class PoolBase // TypeDefIndex: 7
{
	// Fields
	private int version; // 0x10
}

// Namespace: Game
public class Pool<TKey, TValue> : PoolBase // TypeDefIndex: 8
{
	// Fields
	private TKey last; // 0x0
	private TValue value; // 0x0
	private int count; // 0x0
	private static Pool<TKey, TValue> shared; // 0x0
	private static int made; // 0x0

	// Methods

	// RVA: -1 Offset: -1
	public TValue Rent(TKey key) { }
	/* GenericInstMethod :
	|
	|-RVA: 0x1600 Offset: 0xA00 VA: 0x180001600
	|-Pool<object, object>.Rent
	|
	|-RVA: 0x1700 Offset: 0xB00 VA: 0x180001700
	|-Pool<int, Player.Stats>.Rent
	*/
}

// Namespace: 
public struct Pool.Entry<TKey, TValue> // TypeDefIndex: 9
{
	// Fields
	public int next; // 0x0
	public TKey key; // 0x0
	public TValue value; // 0x0
}

// Namespace: Game
public class ScorePool : Pool<byte, long> // TypeDefIndex: 10
{
	// Fields
	private int extra; // 0x30
}

// Namespace: Game
public class OddPool : Pool<byte, long> // TypeDefIndex: 11
{
	// Fields
	private int extra; // 0x20
}

// Namespace: Game.UI
public class Slot // TypeDefIndex: 12
{
	// Fields
	public int index; // 0x10
}

// Namespace: Game.Audio
public class Slot // TypeDefIndex: 13
{
	// Fields
	public float volume; // 0x10
}

// Namespace: Game.UI
public class WideSlot : Slot // TypeDefIndex: 14
{
	// Fields
	public int width; // 0x18
}

// Namespace: Game.Input
public class KeySlot : Slot // TypeDefIndex: 15
{
	// Fields
	public int key; // 0x18
}

// Namespace: 
private struct <PrivateImplementationDetails>.__StaticArrayInitTypeSize=24 // TypeDefIndex: 16
{}

// Namespace: Game.UI
public class Slot // TypeDefIndex: 17
{
	// Fields
	public long other; // 0x10
}

// Namespace: 
internal sealed class <PrivateImplementationDetails> // TypeDefIndex: 18
{
	// Fields
	internal static readonly <PrivateImplementationDetails>.__StaticArrayInitTypeSize=24 A1; // 0x0
	internal static readonly long B2; // 0x18
}

// Namespace: Game
public class Drone : MissingBase // TypeDefIndex: 19
{
	// Fields
	public int fuel; // 0x40
}