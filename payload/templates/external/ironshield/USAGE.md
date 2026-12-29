# Using the packaged Ironshield runtime driver

`tvk.sys` in this folder is IRONMACE Ironshield **1.0.0.167**, signed by IRONMACE. It is provided for generated **External** cheats when **Ironshield** is selected as the runtime driver in New Run (or `driver = "ironshield"` in `cheat.toml`). Personal driver aliases of Ironshield use the same file.

MakingRest does not install or start this driver during analysis, build, or packaging. Install and start it only when you want to run an Ironshield External cheat. The driver is not MakingRest's analysis memory provider.

Newer game builds can install incompatible `tvk.sys` versions (1.0.0.203 and 1.0.0.211 were tested). Do not overwrite the game's driver. Close the game and stop its Tavern anti-cheat worker before registering this packaged copy.

## Install and start

1. Copy `tvk.sys` to a stable local folder of your choice. Do not use a temporary folder.
2. Open an elevated terminal and run these commands, replacing `C:\Drivers\Ironshield\tvk.sys` with the full path to your copy:

```bat
sc.exe create TVK_1_1 type= kernel start= demand binPath= "\??\C:\Drivers\Ironshield\tvk.sys"
reg.exe add "HKLM\SYSTEM\CurrentControlSet\Services\TVK_1_1" /v Platform /t REG_DWORD /d 1 /f
reg.exe add "HKLM\SYSTEM\CurrentControlSet\Services\TVK_1_1" /v App /t REG_DWORD /d 1 /f
sc.exe start TVK_1_1
```

3. Select **Ironshield** for an External cheat in New Run, then build and run the cheat normally.

The generated cheat discovers the registered `tvk.sys` service itself. A failed Ironshield open, read, write, query, or base lookup never falls back to ordinary Process access.

## Stop and remove

Stop the cheat before removing the driver. In an elevated terminal:

```bat
sc.exe stop TVK_1_1
sc.exe delete TVK_1_1
```

The game's own launcher can restore its newer anti-cheat driver the next time the game runs. Register this packaged 1.0.0.167 copy again before running an Ironshield cheat.

## Integrity

- Version: `1.0.0.167`
- SHA-256: `cdd14e7149b6aaf64885dc2ec18e52f8fd472555e2c768766251f9df177cbd4f`
- Origin: IRONMACE CDN, Dark and Darker Hotfix #126 (`Build/Patch/0.17.153.9762/tvk.sys`)
