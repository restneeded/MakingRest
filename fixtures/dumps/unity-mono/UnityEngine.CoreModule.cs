// The parts of UnityEngine.CoreModule that Assembly-CSharp.cs builds on.
using System;

namespace UnityEngine
{
    public class Object
    {
        private IntPtr m_CachedPtr;
    }

    public class Component : Object { }

    public class Behaviour : Component { }

    public class MonoBehaviour : Behaviour { }

    public struct Vector3
    {
        public const float kEpsilon = 0.00001f;
        public static readonly Vector3 zero;
        public float x;
        public float y;
        public float z;
    }
}
