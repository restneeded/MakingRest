// Image 0: mscorlib.dll - 0
// Image 1: Assembly-CSharp.dll - 1024

// Namespace: Game
[Serializable]
public class Player : MonoBehaviour // TypeDefIndex: 1024
{
	// Fields
	public const int MaxHealth = 100;
	private const string Format = "{0"; 
	private static Player instance; // 0x0
	public static int aliveCount; // 0x8
	[ThreadStatic]
	private static int scratch; // 0xFFFFFFFF
	[SerializeField]
	private float health; // 0x18
	private Dictionary<string, List<int>> stats; // 0x20
	public string nickname; // 0x28
	public char grade; // 0x30
	public byte* raw; // 0x38
	private float <Speed>k__BackingField; // 0x40

	// Properties
	public float Speed { get; set; }

	// Methods

	// RVA: 0x1A2B30 Offset: 0x1A1530 VA: 0x1801A2B30
	public void TakeDamage(float amount) { }

	// RVA: 0x1A2C00 Offset: 0x1A1600 VA: 0x1801A2C00
	public void .ctor() { }
}

// Namespace: Game
public enum Player.State // TypeDefIndex: 1025
{
	// Fields
	public int value__; // 0x0
	public const Player.State Idle = 0;
	public const Player.State Dead = 1;
}

// Namespace: 
private struct Player.HitInfo // TypeDefIndex: 1026
{
	// Fields
	public Vector3 point; // 0x0
	public float damage; // 0xC
}

// Namespace: 
[CompilerGenerated]
private sealed class Player.<Respawn>d__12 : IEnumerator<object>, IEnumerator, IDisposable // TypeDefIndex: 1027
{
	// Fields
	private int <>1__state; // 0x10
	private object <>2__current; // 0x18
	public Player <>4__this; // 0x20
}

// Namespace: Game.Pooling
public class Pool<TKey, TValue> : PoolBase // TypeDefIndex: 1028
{
	// Fields
	private Dictionary<TKey, TValue> items; // 0x0
	private int count; // 0x0

	// Methods

	// RVA: -1 Offset: -1
	public TValue Rent(TKey key) { }
	/* GenericInstMethod :
	|
	|-RVA: 0x3C1200 Offset: 0x3BFC00 VA: 0x1803C1200
	|-Pool<int, object>.Rent
	*/
}

// Namespace: UI
internal readonly struct Slot // TypeDefIndex: 1029
{
	// Fields
	public readonly int index; // 0x0
}

// Namespace: Audio
internal class Slot // TypeDefIndex: 1030
{
	// Fields
	public float volume; // 0x10
}
