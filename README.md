<div align="center">

# Courier
[![GitHub](https://img.shields.io/badge/GitHub-Courier-181717?style=for-the-badge&logo=github&logoColor=white)](https://github.com/XoifaiI/Courier) [![Docs](https://img.shields.io/badge/Docs-Read-8B5CF6?style=for-the-badge)](https://xoifaii.github.io/CourierDocs/) [![Benchmarks](https://img.shields.io/badge/Benchmarks-View-FF6A3D?style=for-the-badge)](https://xoifaii.github.io/CourierDocs/docs/benchmarks/)

</div>

## What is this?

A networking library for Roblox that sends the fewest bytes it can, as fast as it can. You design
a schema, and the Courier compiler turns it into strictly typed Luau that packs every value into
exactly the bits it needs and validates every value it reads.

```luau
enum Weapon { Sword, Bow, Staff }

event Shoot from Client {
	Weapon: Weapon,
	Target: Instance(BasePart),
	Aim: vector(-1..1, 0.001),
}

event Damaged from Server unreliable {
	Amount: int(0..100),
	Health: int(0..100),
}

function Buy from Client { Item: u16, Count: u8 } -> { Granted: bool, Balance: u32 }
```

```luau
-- client
local Net = require(ReplicatedStorage.Net.Client)

Net.Shoot.Fire("Bow", Target, Camera.CFrame.LookVector)
local Succeeded, Granted, Balance = Net.Buy.Invoke(5, 3):Wait()
```

```luau
-- server
local Net = require(ReplicatedStorage.Net.Server)

Net.Shoot.On(function(Player, Weapon, Target, Aim)
	print(Player, Weapon, Target, Aim)
end)

Net.Buy.On(function(Player, Item, Count)
	return true, 985
end)

Net.Damaged.FireAll(10, 90)
```

Each side requires its own module, which has only the calls that side can make. The schema's
types, for code both sides share, are in `Net.Types`.

`Shoot` is 37 bits, id included. `Damaged` is 14. The part costs nothing, it goes alongside.

Clients can send anything, so every value is checked as it's read. If one is wrong, the whole
frame is yeeted and your handler never sees it.

## Features

- **Bit packed** | a bool is 1 bit, `int(0..100)` is 7
- **One call per frame** | everything a player gets in a frame goes out together
- **Typed** | every Fire and On is typed from the schema
- **Validated** | bad values never reach a handler; `@utf8` and `@finite` also refuse text that isn't UTF-8 and NaN or infinity
- **Fast** | generated for `--!native`
- **Functions** | `Invoke` returns a Future, whose `Wait` says whether the call succeeded before its results
- **Instances** | wait on parts that haven't streamed in yet
- **Middleware** | typed per event, or on every event at once
- **Smaller types** | `unit(0.5)` sends a direction in 2 numbers, `ascii` packs 8 characters into 7 bytes
- **Attributes** | `@sorted` sends a list as the gaps between its items, `@delta` only the fields that changed (and of a list, only its changed items), `@hot` gives an event a shorter id; `@soa` and `@view` skip the table per item when reading
- **Editor support** | hover an event to see its size, errors as you type; `courier vscode` installs it
- **Watch mode** | recompiles when you save

## Types

The generated modules and the runtime are typed for Luau's new type solver. They run under the
old one too, but it reports errors in their types.

## License

This project has the [MIT License](https://github.com/XoifaiI/Courier/blob/main/LICENSE).
