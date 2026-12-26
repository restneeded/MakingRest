// Image 0: mscorlib.dll - 0
// Image 1: Assembly-CSharp.dll - 2

// Namespace: System
public class String // TypeDefIndex: 0
{
	// Fields
	private int m_stringLength; // 0x10
	private char m_firstChar; // 0x14
}

// Namespace: System
public class Object // TypeDefIndex: 1
{}

// Namespace: Game
public class Entity // TypeDefIndex: 2
{
	// Fields
	protected int id; // 0x10
	protected float health; // 0x14
	protected Entity target; // 0x18

	// Methods

	// RVA: $0
	public virtual void TakeDamage(float amount) { }

	// RVA: $6
	private void OnEnable() { }
}

// Namespace: Game
public class Player : Entity // TypeDefIndex: 3
{
	// Fields
	private Player.State state; // 0x20
	private int lives; // 0x24
	private Pool<Entity> pool; // 0x28
	private static Player instance; // 0x0
	public static int alive; // 0x8

	// Methods

	// RVA: $1
	public override void TakeDamage(float amount) { }

	// RVA: $2
	public static Player get_Instance() { }

	// RVA: $6
	private void OnDisable() { }

	// RVA: $7
	private static void Log(string text) { }
}

// Namespace: 
public enum Player.State // TypeDefIndex: 4
{
	// Fields
	public int value__; // 0x0
	public const Player.State Idle = 0;
	public const Player.State Running = 1;
	public const Player.State Dead = 2;
}

// Namespace: Game
public class Pool<T> // TypeDefIndex: 5
{
	// Fields
	private T[] items; // 0x0
	private int count; // 0x0

	// Methods

	// RVA: -1 Offset: -1
	public void Return(T item) { }
	/* GenericInstMethod :
	|
	|-RVA: $3
	|-Pool<object>.Return
	*/
}

// Namespace: UI
public class Slot // TypeDefIndex: 6
{
	// Fields
	public int index; // 0x10

	// Methods

	// RVA: $4
	public void Refresh() { }
}

// Namespace: Audio
public class Slot // TypeDefIndex: 7
{
	// Fields
	public float volume; // 0x10

	// Methods

	// RVA: $5
	public void Refresh() { }
}