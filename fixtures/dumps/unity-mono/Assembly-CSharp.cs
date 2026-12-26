// A game in the shapes that managed metadata makes hard. README.md says how to build it.
using System;
using System.Collections;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using UnityEngine;

namespace Game
{
    public interface IDamageable
    {
        int Health { get; }
        void Hit(int amount);
    }

    public interface IPool<T>
    {
        T Take();
    }

    public enum Team : byte
    {
        None,
        Red,
        Blue = 5,
    }

    public abstract class Entity : MonoBehaviour, IDamageable
    {
        public const int MaxHealth = 100;
        public static int Alive;
        [ThreadStatic] private static int scratch;
        protected int health = MaxHealth;
        public string title;

        public int Health { get { return health; } }

        public virtual void Hit(int amount)
        {
            health -= amount;
            scratch = amount;
        }
    }

    public class Player : Entity
    {
        private const string Greeting = "class { hi; }";
        public static Player Local;
        public bool alive;
        public Vector3 position;
        public Team team;
        public Stats stats;
        public Inventory<Item> bag = new Inventory<Item>();
        public Dictionary<string, List<int>> scores = new Dictionary<string, List<int>>();

        public int Lives { get; set; }

        public override void Hit(int amount)
        {
            base.Hit(amount);
            stats.kills = 0;
            Local = this;
        }

        public void Hit(int amount, Entity by)
        {
            by.title = Greeting;
            Hit(amount);
        }

        public void HitAll()
        {
            Alive = 0;
        }

        public IEnumerator Respawn()
        {
            yield return null;
            alive = true;
            HitAll();
        }

        public struct Stats
        {
            public static Stats Empty;
            public int kills;
            public string rank;
        }

        public class Slot<T>
        {
            public T item;
            public int count;

            public enum Kind
            {
                Empty,
                Full,
            }
        }
    }

    public class Item { }

    public class Weapon : Item, IComparable<Weapon>
    {
        public float damage;

        int IComparable<Weapon>.CompareTo(Weapon other)
        {
            return damage.CompareTo(other.damage);
        }
    }

    public class Inventory<T> : IPool<T> where T : class, new()
    {
        private int used;
        private List<T> items = new List<T>();

        public T Take()
        {
            used++;
            return Make<T>();
        }

        private static TItem Make<TItem>() where TItem : new()
        {
            return new TItem();
        }

        public class Entry<TKey>
        {
            public TKey key;
            public T value;
        }
    }

    public class Counter<T>
    {
        public static int Shared;
        public T first;
        public int total;

        public void Add()
        {
            total++;
        }
    }

    public class Scores : Counter<short>
    {
        public byte best;
    }

    public class Arena
    {
        private int round;
        private IDamageable target;
        private Counter<double> hits;
        private Scores scores;
        private int? limit;
        private int after;

        public void Fire()
        {
            target.Hit(5);
            hits.Add();
            hits.total = scores.best;
            Player.Local.Hit(round);
            Action again = Fire;
            again();
        }

        [DllImport("plugin", EntryPoint = "fire_ray")]
        private static extern int Ray(IntPtr from, out Vector3 hit);
    }

    [StructLayout(LayoutKind.Explicit)]
    public struct Bits
    {
        [FieldOffset(0)] public int raw;
        [FieldOffset(0)] public float real;
        [FieldOffset(6)] public short tail;
    }

    [StructLayout(LayoutKind.Sequential)]
    public class Shared
    {
        public int first;
        public string name;
        public byte last;
    }
}

namespace UI
{
    public class Panel
    {
        public int index;
    }
}

namespace Audio
{
    public class Panel
    {
        public float volume;
    }
}
