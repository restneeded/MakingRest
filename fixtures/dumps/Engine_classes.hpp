#pragma once

// Package: Engine

#include "Basic.hpp"

namespace SDK
{

class AController;

// Class Engine.Actor
// 0x0268 (0x0290 - 0x0028)
class AActor : public UObject
{
public:
	struct FActorTickFunction                     PrimaryActorTick;                                  // 0x0028(0x0030)(Edit, DisableEditOnInstance, NativeAccessSpecifierPublic)
	uint8                                         bNetTemporary : 1;                                 // 0x0058(0x0001)(BitIndex: 0x00, PropSize: 0x0001 (NoDestructor, HasGetValueTypeHash))
	uint8                                         bHidden : 1;                                       // 0x0058(0x0001)(BitIndex: 0x06, PropSize: 0x0001 (Edit, Net, NoDestructor))
	uint8                                         Pad_59[0x7];                                       // 0x0059(0x0007)(Fixing Size After Last Property [ Dumper-7 ])
	class AActor*                                 Owner;                                             // 0x0060(0x0008)(Net, ZeroConstructor, NoDestructor)
	TArray<class AActor*>                         Children;                                          // 0x0068(0x0010)(ZeroConstructor, NativeAccessSpecifierPrivate)
	TMap<class FName, struct FVector>             Sockets;                                           // 0x0078(0x0050)(NativeAccessSpecifierPrivate)
	TMulticastInlineDelegate<void(class AActor* DestroyedActor)> OnDestroyed;                        // 0x00C8(0x0010)(ZeroConstructor, BlueprintAssignable)
	int32                                         AmmoSlots[0x4];                                    // 0x00D8(0x0010)(Edit, NoDestructor)

public:
	void K2_DestroyActor();
	struct FVector K2_GetActorLocation() const;

public:
	static class UClass* StaticClass()
	{
		return StaticClassImpl<"Actor">();
	}
	static class AActor* GetDefaultObj()
	{
		return GetDefaultObjImpl<AActor>();
	}
};

// Class Engine.Pawn
// 0x0060 (0x02F0 - 0x0290)
class alignas(0x10) APawn final : public AActor
{
public:
	float                                         Health;                                            // 0x0290(0x0004)(Edit, Net, NoDestructor)
};

}
