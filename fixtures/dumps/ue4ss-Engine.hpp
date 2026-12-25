enum class ENetRole {
    ROLE_None = 0,
    ROLE_SimulatedProxy = 1,
    ROLE_MAX = 5,
};

struct FHitResult
{
    int32 FaceIndex;                                                                  // 0x0000 (size: 0x4)
    TWeakObjectPtr<class AActor> Actor;                                               // 0x0068 (size: 0x8)

}; // Size: 0x88

class APlayerState : public AInfo
{
    float Score;                                                                      // 0x0220 (size: 0x4)
    char padding_0[0x4];                                                              // 0x0224 (size: 0x4)
    class APawn* PawnPrivate;                                                         // 0x0280 (size: 0x8)

    void OnRep_Score();
    class APawn* GetPawn();
}; // Size: 0x320
