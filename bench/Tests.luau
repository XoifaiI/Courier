--!strict

--[=[
	Tests: the 100 events every library sends, each a list of fields with a spec of what the field
	holds (an int range, a float range and step, a direction to some degrees, a list of up to some
	items), written to match schemas/Bench.courier field for field. The other libraries' schemas
	are written by hand to meet the same specs, each with its own types.

	Pool builds an event's messages from a fixed seed with a small PRNG of its own, so every
	library and every run sends the same values, and it runs under luau.exe with shims as well as
	in Roblox. A message is the event's arguments in field order, with n set. Floats are made on
	their step's grid, f32s are rounded to f32, and an event marked Delta changes one field from
	each message to the next, as a game's state does. An Instance field takes one of the parts
	UseParts was given, the same list in the same order on the server and the client, so a pool
	that holds one is built only after UseParts.

	Largest builds the event's most expensive valid message: every list, map, string and buffer at
	its most, every optional present, every union at its costliest variant by Cost, a rough count
	of bytes. The Attack run fires it to see what the most work a client can ask for costs.

	Same compares a delivered message with the one sent within what each spec promises: half a
	step for a quantized float or vector, the degrees of a direction or rotation, exactly for the
	rest, an instance included. Valid checks a delivered message against the specs alone, for the
	Attack run: ranges with a step of slack, a direction of length 1, a rotation that is a proper
	rotation of finite numbers (and, for a rotation alone, at the origin), ASCII text that is
	ASCII and exact text of its length, sorted and distinct lists that are, and an instance by its
	class, or nil, as an instance gone from the server by the time it reads one arrives as nil in
	every library. Shape turns a message into a library's form: @soa lists as columns for Courier, buffers
	as strings for Satset. Same and Valid take the form the message arrived in.

	Schedule is the order the Benchmark run fires events in: every event in turn, so any run of
	#Events slots in a row holds each event once.

	Return type: the Tests module
	Example usage:
		for _, Event in Tests.Events do
			local Message = Tests.Pool(Event)[1]
			Library.Fire[Event.Name](Message)
		end
--]=]

export type Spec = {
	Kind: string,
	Min: number?,
	Max: number?,
	Step: number?,
	Degrees: number?,
	Exact: boolean?,
	Ascii: boolean?,
	Names: { string }?,
	Fields: { Field }?,
	Variants: { Variant }?,
	Item: Spec?,
	Key: Spec?,
	Value: Spec?,
	Inner: Spec?,
	Columns: boolean?,
	Sorted: boolean?,
	Distinct: boolean?,
	Class: string?,
}

export type Field = { Name: string, Spec: Spec }

export type Variant = { Name: string, Fields: { Field } }

export type Event = {
	Name: string,
	Reliable: boolean,
	Delta: boolean,
	Fields: { Field },
}

export type Message = { [number]: any, n: number }

export type Form = { Columns: boolean?, DeepColumns: boolean?, BufferAsString: boolean? }

type ListOptions = { Exact: boolean?, Columns: boolean?, Sorted: boolean?, Distinct: boolean? }

type EventOptions = { Unreliable: boolean?, Delta: boolean? }

type Rng = { Next: () -> number, Int: (Min: number, Max: number) -> number }

local SEED = 0x2545F491
local POOL_SIZE = 16
local OPTIONAL_NIL = 0.25
local TEXT = "abcdefghijklmnopqrstuvwxyz ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
local RELATIVE_SLACK = 1e-6
local UNIT_SLACK = 0.01
local ROTATION_SLACK = 0.002
local ORIGIN_SLACK = 1e-6

local F32_SCRATCH = buffer.create(4)

local function F32(Value: number): number
	buffer.writef32(F32_SCRATCH, 0, Value)
	return buffer.readf32(F32_SCRATCH, 0)
end

local function NewRng(Seed: number): Rng
	local State = bit32.bor(Seed, 1)
	local function Next(): number
		State = bit32.bxor(State, bit32.lshift(State, 13))
		State = bit32.bxor(State, bit32.rshift(State, 17))
		State = bit32.bxor(State, bit32.lshift(State, 5))
		return State / 4294967296
	end
	return {
		Next = Next,
		Int = function(Min: number, Max: number): number
			return Min + math.floor(Next() * (Max - Min + 1))
		end,
	}
end

local function Int(Min: number, Max: number): Spec
	return { Kind = "Int", Min = Min, Max = Max }
end

local function Float(Min: number, Max: number, Step: number): Spec
	return { Kind = "Float", Min = Min, Max = Max, Step = Step }
end

local function Vector(Min: number, Max: number, Step: number): Spec
	return { Kind = "Vector", Min = Min, Max = Max, Step = Step }
end

local function Unit(Degrees: number): Spec
	return { Kind = "Unit", Degrees = Degrees }
end

local function Rotation(Degrees: number): Spec
	return { Kind = "Rotation", Degrees = Degrees }
end

local function Frame(Min: number, Max: number, Step: number, Degrees: number): Spec
	return { Kind = "CFrame", Min = Min, Max = Max, Step = Step, Degrees = Degrees }
end

local function Text(Max: number): Spec
	return { Kind = "String", Max = Max }
end

local function Ascii(Max: number, Exact: boolean?): Spec
	return { Kind = "String", Max = Max, Exact = Exact, Ascii = true }
end

local function Blob(Max: number): Spec
	return { Kind = "Buffer", Max = Max }
end

local function InstanceOf(Class: string): Spec
	return { Kind = "Instance", Class = Class }
end

local function Enum(Names: { string }): Spec
	return { Kind = "Enum", Names = Names }
end

local function Fields(Pairs: { { any } }): { Field }
	local Out: { Field } = {}
	for _, Pair in Pairs do
		table.insert(Out, { Name = Pair[1], Spec = Pair[2] })
	end
	return Out
end

local function Struct(Pairs: { { any } }): Spec
	return { Kind = "Struct", Fields = Fields(Pairs) }
end

local function Union(Pairs: { { any } }): Spec
	local Variants: { Variant } = {}
	for _, Pair in Pairs do
		table.insert(Variants, { Name = Pair[1], Fields = Fields(Pair[2] or {}) })
	end
	return { Kind = "Union", Variants = Variants }
end

local function List(Item: Spec, Max: number, Options: ListOptions?): Spec
	local Given: ListOptions = Options or {}
	return {
		Kind = "List",
		Item = Item,
		Max = Max,
		Exact = Given.Exact,
		Columns = Given.Columns,
		Sorted = Given.Sorted,
		Distinct = Given.Distinct,
	}
end

local function Map(Key: Spec, Value: Spec, Max: number): Spec
	return { Kind = "Map", Key = Key, Value = Value, Max = Max }
end

local function Opt(Inner: Spec): Spec
	return { Kind = "Optional", Inner = Inner }
end

local BOOL: Spec = { Kind = "Bool" }
local F32_SPEC: Spec = { Kind = "F32" }
local F64_SPEC: Spec = { Kind = "F64" }
local U8 = Int(0, 255)
local U16 = Int(0, 65535)
local U32 = Int(0, 4294967295)
local I8 = Int(-128, 127)
local I16 = Int(-32768, 32767)
local I32 = Int(-2147483648, 2147483647)

local WORLD = Vector(-2048, 2048, 0.01)
local PART = InstanceOf("BasePart")

local TEAM = Enum({ "Red", "Blue", "Green", "Yellow" })
local STANCE = Enum({ "Standing", "Crouching", "Prone", "Sliding", "Airborne" })
local ITEM_KIND = Enum({ "Weapon", "Armor", "Consumable", "Material", "Quest", "Cosmetic" })
local RARITY = Enum({ "Common", "Uncommon", "Rare", "Epic", "Legendary" })
local DAMAGE = Enum({ "Physical", "Fire", "Ice", "Lightning", "Poison", "True" })
local CHANNEL = Enum({ "All", "Team", "Party", "Whisper", "System" })
local EMOTE = Enum({ "Wave", "Dance", "Point", "Cheer", "Sit", "Laugh" })

local VITALS = Struct({ { "Health", Int(0, 1000) }, { "Shield", Int(0, 500) }, { "Stamina", Float(0, 100, 0.1) } })
local ITEM = Struct({
	{ "Id", U16 },
	{ "Kind", ITEM_KIND },
	{ "Rarity", RARITY },
	{ "Count", Int(1, 999) },
	{ "Durability", Opt(Float(0, 1, 0.01)) },
})
local SLOT = Struct({ { "Index", U8 }, { "Item", Opt(ITEM) } })
local UNIT = Struct({
	{ "Id", U16 },
	{ "At", WORLD },
	{ "Facing", Unit(1) },
	{ "Team", TEAM },
	{ "Vitals", VITALS },
	{ "Stance", STANCE },
})
local HIT = Struct({
	{ "Target", U16 },
	{ "Amount", Int(0, 10000) },
	{ "Kind", DAMAGE },
	{ "Critical", BOOL },
	{ "At", WORLD },
})
local MODIFIER =
	Struct({ { "Stat", U8 }, { "Amount", Float(-100, 100, 0.01) }, { "Seconds", Opt(Float(0, 600, 0.1)) } })
local PROJECTILE =
	Struct({ { "Id", U32 }, { "Origin", WORLD }, { "Velocity", Vector(-500, 500, 0.01) }, { "Kind", U8 } })
local SCORE = Struct({
	{ "Player", U32 },
	{ "Kills", U16 },
	{ "Deaths", U16 },
	{ "Assists", U16 },
	{ "Points", I32 },
	{ "Team", TEAM },
})
local CELL = Struct({ { "X", I16 }, { "Z", I16 }, { "Height", Float(-256, 256, 0.05) }, { "Material", U8 } })
local QUEST = Struct({ { "Id", U16 }, { "Step", U8 }, { "Progress", List(U16, 8) }, { "Done", BOOL } })
local PIECE = Struct({ { "Kind", U16 }, { "At", Vector(-256, 256, 0.25) }, { "Turn", Rotation(45) }, { "Color", U8 } })
local MARKER = Struct({ { "At", Vector(-2048, 2048, 1) }, { "Kind", U8 }, { "Team", Opt(TEAM) } })
local MOMENT = Struct({ { "Time", F64_SPEC }, { "Pose", Frame(-2048, 2048, 0.01, 1) } })

local ABILITY = Union({
	{ "Dash", { { "Direction", Unit(1) } } },
	{ "Blink", { { "To", WORLD } } },
	{ "Shield", { { "Seconds", Float(0, 10, 0.1) } } },
	{ "Heal", { { "Target", U16 }, { "Amount", U16 } } },
	{ "Summon", { { "Creature", U8 }, { "At", WORLD }, { "Count", Int(1, 8) } } },
})
local INTERACTION = Union({
	{ "Door", { { "Id", U16 }, { "Open", BOOL } } },
	{ "Lever", { { "Id", U16 }, { "State", U8 } } },
	{ "Chest", { { "Id", U16 } } },
	{ "Talk", { { "Npc", U16 }, { "Line", U8 } } },
})
local CHANGE = Union({
	{ "Added", { { "Item", ITEM } } },
	{ "Removed", { { "Slot", U8 } } },
	{ "Moved", { { "From", U8 }, { "To", U8 } } },
	{ "Split", { { "Slot", U8 }, { "Count", U16 } } },
})

local Events: { Event } = {}
local ByName: { [string]: Event } = {}

local function Define(Name: string, Options: EventOptions, Pairs: { { any } })
	local Event: Event = {
		Name = Name,
		Reliable = not Options.Unreliable,
		Delta = Options.Delta == true,
		Fields = Fields(Pairs),
	}
	table.insert(Events, Event)
	ByName[Name] = Event
end

local UNRELIABLE: EventOptions = { Unreliable = true }
local RELIABLE: EventOptions = {}
local DELTA: EventOptions = { Delta = true }

Define("Move", UNRELIABLE, { { "Direction", Vector(-1, 1, 0.01) }, { "Sprint", BOOL }, { "Seq", U16 } })
Define("Look", UNRELIABLE, { { "Yaw", Float(0, 360, 0.1) }, { "Pitch", Float(-90, 90, 0.1) } })
Define("Aim", UNRELIABLE, { { "Origin", WORLD }, { "Direction", Unit(0.5) }, { "Zoomed", BOOL } })
Define("Jump", RELIABLE, { { "Seq", U16 } })
Define("Crouch", RELIABLE, { { "Down", BOOL } })
Define("SetStance", RELIABLE, { { "Stance", STANCE } })
Define("Footstep", UNRELIABLE, { { "At", Vector(-2048, 2048, 0.1) }, { "Material", U8 }, { "Loud", BOOL } })
Define("Interact", RELIABLE, { { "What", INTERACTION } })
Define("PlayEmote", RELIABLE, { { "Emote", EMOTE } })
Define("Ping", UNRELIABLE, { { "Sent", F64_SPEC }, { "Seq", U32 } })
Define("Teleport", RELIABLE, { { "To", Frame(-2048, 2048, 0.01, 0.5) } })
Define("Camera", UNRELIABLE, { { "View", Frame(-2048, 2048, 0.01, 0.25) }, { "Fov", F32_SPEC } })

Define("Fire", RELIABLE, { { "Weapon", U16 }, { "Origin", WORLD }, { "Direction", Unit(0.25) }, { "Seq", U32 } })
Define("HitReport", RELIABLE, { { "Hits", List(HIT, 8) } })
Define("Melee", RELIABLE, { { "Target", PART }, { "Combo", Int(1, 5) }, { "Heavy", BOOL } })
Define("Reload", RELIABLE, { { "Weapon", U16 }, { "Ammo", Int(0, 300) } })
Define("SwitchWeapon", RELIABLE, { { "Slot", Int(0, 9) } })
Define("CastAbility", RELIABLE, { { "Ability", ABILITY }, { "Seq", U16 } })
Define("CancelAbility", RELIABLE, { { "Seq", U16 } })
Define("Block", RELIABLE, { { "Holding", BOOL }, { "Direction", Opt(Unit(5)) } })
Define("Parry", RELIABLE, { { "Target", PART }, { "Timing", Float(0, 1, 0.001) } })
Define("Grenade", RELIABLE, {
	{ "Origin", WORLD },
	{ "Velocity", Vector(-500, 500, 0.01) },
	{ "Fuse", Float(0, 10, 0.01) },
	{ "Kind", U8 },
})
Define("Projectiles", RELIABLE, { { "Shots", List(PROJECTILE, 32, { Columns = true }) } })
Define("Explosion", RELIABLE, { { "At", WORLD }, { "Radius", Float(0, 100, 0.1) }, { "Hits", List(HIT, 16) } })
Define("Knockback", RELIABLE, { { "Target", PART }, { "Force", Vector(-500, 500, 0.01) } })
Define("Effects", RELIABLE, { { "Target", U16 }, { "Effects", List(MODIFIER, 8) } })
Define("Revive", RELIABLE, { { "Target", PART } })
Define("Downed", RELIABLE, { { "By", Opt(U16) }, { "Kind", DAMAGE } })
Define("Spectate", RELIABLE, { { "Target", Opt(U16) } })
Define("Mark", RELIABLE, { { "At", WORLD }, { "Kind", U8 }, { "Note", Opt(Ascii(24)) } })

Define("Equip", RELIABLE, { { "Slot", U8 } })
Define("Unequip", RELIABLE, { { "Slot", U8 } })
Define("MoveItem", RELIABLE, { { "Change", CHANGE } })
Define("UseItem", RELIABLE, { { "Slot", U8 }, { "Target", Opt(U16) } })
Define("DropItem", RELIABLE, { { "Slot", U8 }, { "Count", Int(1, 999) }, { "At", WORLD } })
Define("PickUp", RELIABLE, { { "Ids", List(Int(0, 1000000), 16, { Sorted = true, Distinct = true }) } })
Define("Craft", RELIABLE, { { "Recipe", U16 }, { "Times", Int(1, 99) }, { "Ingredients", List(SLOT, 8) } })
Define("Buy", RELIABLE, { { "Shop", U16 }, { "Item", U16 }, { "Count", Int(1, 99) } })
Define("Sell", RELIABLE, { { "Items", Map(U8, Int(1, 999), 32) } })
Define("Trade", RELIABLE, { { "With", U32 }, { "Offer", List(ITEM, 16) }, { "Gold", U32 }, { "Accepted", BOOL } })
Define("Inventory", RELIABLE, { { "Slots", List(SLOT, 64) } })
Define("Loadout", RELIABLE, {
	{ "Primary", Opt(ITEM) },
	{ "Secondary", Opt(ITEM) },
	{ "Gadgets", List(ITEM, 4) },
	{ "Armor", Map(U8, ITEM, 6) },
})
Define("Wallet", RELIABLE, { { "Gold", U32 }, { "Gems", U32 }, { "Tokens", Map(Ascii(12), U32, 8) } })
Define("Repair", RELIABLE, { { "Slots", List(Int(0, 63), 16, { Sorted = true, Distinct = true }) } })
Define("Salvage", RELIABLE, { { "Slot", U8 }, { "Keep", List(BOOL, 8) } })

Define("Chat", RELIABLE, { { "Channel", CHANNEL }, { "Text", Text(200) }, { "To", Opt(U32) } })
Define("Typing", RELIABLE, { { "Typing", BOOL } })
Define("PartyInvite", RELIABLE, { { "Player", U32 } })
Define("PartyAnswer", RELIABLE, { { "Party", U32 }, { "Accept", BOOL } })
Define("Party", RELIABLE, { { "Members", List(U32, 8) }, { "Leader", U32 }, { "Name", Opt(Text(32)) } })
Define("Friend", RELIABLE, { { "Player", U32 }, { "Add", BOOL } })
Define("ReportPlayer", RELIABLE, { { "Player", U32 }, { "Reason", U8 }, { "Details", Opt(Text(500)) } })
Define("Voice", UNRELIABLE, { { "Data", Blob(512) }, { "Seq", U16 } })
Define("Gesture", RELIABLE, { { "Emote", EMOTE }, { "Target", Opt(U16) } })
Define("Nameplate", RELIABLE, { { "Title", Ascii(24) }, { "Color", Int(0, 16777215) } })
Define("Guild", RELIABLE, { { "Name", Text(32) }, { "Tag", Ascii(4, true) }, { "Members", Map(U32, U8, 100) } })
Define("Whisper", RELIABLE, { { "To", U32 }, { "Text", Text(200) } })
Define("BlockPlayer", RELIABLE, { { "Player", U32 }, { "Blocked", BOOL } })

Define("Place", RELIABLE, { { "Piece", U16 }, { "At", Frame(-2048, 2048, 0.5, 45) } })
Define("RemovePieces", RELIABLE, { { "Pieces", List(U32, 32) } })
Define("Paint", RELIABLE, { { "Piece", U32 }, { "Color", Int(0, 16777215) }, { "Material", U8 } })
Define("Terrain", RELIABLE, { { "Cells", List(CELL, 64, { Columns = true }) } })
Define("Door", RELIABLE, { { "Door", PART }, { "Open", BOOL } })
Define("Drive", UNRELIABLE, {
	{ "Throttle", Float(-1, 1, 0.01) },
	{ "Steer", Float(-1, 1, 0.01) },
	{ "Brake", BOOL },
	{ "Boost", BOOL },
})
Define("Seat", RELIABLE, { { "Vehicle", U16 }, { "Seat", Int(0, 7) } })
Define("VehicleState", UNRELIABLE, {
	{ "Pose", Frame(-2048, 2048, 0.01, 0.25) },
	{ "Velocity", Vector(-500, 500, 0.01) },
	{ "Wheels", List(Float(-1, 1, 0.01), 4, { Exact = true }) },
})
Define("Waypoints", RELIABLE, { { "Points", List(Vector(-2048, 2048, 0.1), 16) } })
Define("Scan", RELIABLE, { { "Origin", WORLD }, { "Radius", Float(0, 500, 0.5) }, { "Found", List(U16, 32) } })
Define("Harvest", RELIABLE, { { "Node", U32 }, { "Tool", U16 }, { "Yield", Int(0, 100) } })
Define("Plant", RELIABLE, { { "Seed", U16 }, { "At", WORLD }, { "Turn", Rotation(5) } })
Define("WeatherVote", RELIABLE, { { "Choice", Int(0, 3) } })
Define("Blueprint", RELIABLE, { { "Name", Text(32) }, { "Pieces", List(PIECE, 128) } })

Define("Snapshot", RELIABLE, { { "Units", List(UNIT, 64, { Columns = true }) }, { "Tick", U32 } })
Define("State", DELTA, {
	{ "At", WORLD },
	{ "Velocity", Vector(-200, 200, 0.01) },
	{ "Vitals", VITALS },
	{ "Stance", STANCE },
	{ "Equipped", Opt(U16) },
	{ "Effects", List(MODIFIER, 8) },
})
Define(
	"Scoreboard",
	RELIABLE,
	{ { "Scores", List(SCORE, 32) }, { "Round", U16 }, { "Remaining", Float(0, 3600, 0.1) } }
)
Define("Quests", RELIABLE, { { "Active", List(QUEST, 10) } })
Define("Settings", RELIABLE, {
	{ "Volume", F32_SPEC },
	{ "Music", F32_SPEC },
	{ "Sensitivity", F32_SPEC },
	{ "Fov", Float(50, 120, 1) },
	{ "InvertY", BOOL },
	{ "Keys", Map(Ascii(16), U16, 32) },
})
Define("Progress", DELTA, {
	{ "Levels", Map(U8, U16, 20) },
	{ "Xp", U32 },
	{ "Talents", List(Int(0, 200), 40, { Sorted = true, Distinct = true }) },
})
Define("MapChunk", RELIABLE, {
	{ "X", I16 },
	{ "Z", I16 },
	{ "Heights", List(Float(-256, 256, 0.05), 256, { Exact = true }) },
	{ "Materials", List(U8, 256, { Exact = true }) },
})
Define("Leaderboard", RELIABLE, { { "Rows", Map(U32, SCORE, 100) } })
Define("Achievements", RELIABLE, {
	{ "Unlocked", List(Int(0, 4095), 64, { Sorted = true, Distinct = true }) },
	{ "Progress", Map(U16, Float(0, 1, 0.001), 32) },
})
Define("Minimap", RELIABLE, { { "Markers", List(MARKER, 32) } })
Define("Replay", RELIABLE, { { "Moments", List(MOMENT, 16) } })
Define("Telemetry", RELIABLE, {
	{ "Fps", Float(0, 240, 0.1) },
	{ "Latency", Float(0, 2000, 0.1) },
	{ "Memory", F32_SPEC },
	{ "Region", Ascii(8) },
	{ "Flags", List(BOOL, 16, { Exact = true }) },
})

Define("Heartbeat", RELIABLE, { { "Seq", U32 }, { "Time", F64_SPEC } })
Define("Ready", RELIABLE, { { "Loaded", BOOL }, { "Version", U16 } })
Define("Vote", RELIABLE, { { "Option", Int(0, 7) } })
Define("KickPlayer", RELIABLE, { { "Player", U32 }, { "Reason", Opt(Text(100)) } })
Define("Command", RELIABLE, { { "Name", Ascii(24) }, { "Args", List(Text(64), 8) } })
Define("Purchase", RELIABLE, { { "Product", U32 }, { "Receipt", Ascii(32, true) } })
Define("Tutorial", RELIABLE, { { "Step", U8 }, { "Skipped", BOOL } })
Define("SavePreset", RELIABLE, { { "Name", Text(24) }, { "Items", List(U16, 12) } })
Define("BugReport", RELIABLE, { { "Message", Text(1000) }, { "Stack", Opt(Ascii(500)) }, { "Platform", U8 } })
Define("Analytics", RELIABLE, { { "Name", Ascii(32) }, { "Values", Map(Ascii(16), F64_SPEC, 16) } })
Define("Cursor", UNRELIABLE, { { "X", Float(0, 1, 0.0001) }, { "Y", Float(0, 1, 0.0001) } })
Define("Select", RELIABLE, { { "Units", List(U16, 64, { Distinct = true }) } })
Define("Order", RELIABLE, { { "Units", List(U16, 64) }, { "Target", WORLD }, { "Mode", U8 } })
Define("Formation", RELIABLE, { { "Slots", Map(U16, Vector(-50, 50, 0.1), 32) } })
Define("Signal", RELIABLE, { { "Code", I32 }, { "Value", I8 } })
Define("Clock", RELIABLE, { { "Time", F64_SPEC }, { "Drift", F32_SPEC }, { "Tick", U32 } })

assert(#Events == 100, "Tests: there must be 100 events")

local Parts: { any } = {}

local Generate: (Spec: Spec, Rng: Rng) -> any

local function Grid(Min: number, Max: number, Step: number, Rng: Rng): number
	local Value = Min + Rng.Int(0, math.floor((Max - Min) / Step + 1e-9)) * Step
	return math.clamp(math.round(Value / Step) * Step, Min, Max)
end

local function Direction(Rng: Rng): (number, number, number)
	while true do
		local X, Y, Z = Rng.Next() * 2 - 1, Rng.Next() * 2 - 1, Rng.Next() * 2 - 1
		local Length = math.sqrt(X * X + Y * Y + Z * Z)
		if Length > 0.1 and Length <= 1 then
			return X / Length, Y / Length, Z / Length
		end
	end
end

local function RandomFrame(X: number, Y: number, Z: number, Rng: Rng): CFrame
	local QX, QY, QZ = Direction(Rng)
	local Angle = Rng.Next() * math.pi
	local Sine = math.sin(Angle / 2)
	return CFrame.new(X, Y, Z, QX * Sine, QY * Sine, QZ * Sine, math.cos(Angle / 2))
end

local function RandomText(Max: number, Exact: boolean?, Ascii: boolean?, Rng: Rng): string
	local Length = if Exact then Max else Rng.Int(0, Max)
	local Parts = table.create(Length)
	local Bytes = 0
	while Bytes < Length do
		if not Ascii and Bytes + 2 <= Length and Rng.Next() < 0.05 then
			table.insert(Parts, "é")
			Bytes += 2
		else
			local At = Rng.Int(1, #TEXT)
			table.insert(Parts, string.sub(TEXT, At, At))
			Bytes += 1
		end
	end
	return table.concat(Parts)
end

local function GenerateFields(List: { Field }, Out: { [string]: any }, Rng: Rng): { [string]: any }
	for _, Field in List do
		Out[Field.Name] = Generate(Field.Spec, Rng)
	end
	return Out
end

local function GenerateList(Spec: Spec, Rng: Rng): { any }
	local Item = Spec.Item :: Spec
	local Max = Spec.Max :: number
	local Count = if Spec.Exact then Max else Rng.Int(0, Max)
	if Spec.Distinct then
		local Seen: { [any]: boolean } = {}
		local Out = {}
		local Tries = 0
		while #Out < Count and Tries < Count * 20 do
			Tries += 1
			local Value = Generate(Item, Rng)
			if not Seen[Value] then
				Seen[Value] = true
				table.insert(Out, Value)
			end
		end
		if Spec.Sorted then
			table.sort(Out)
		end
		return Out
	end
	local Out = table.create(Count)
	for Index = 1, Count do
		Out[Index] = Generate(Item, Rng)
	end
	return Out
end

local function GenerateMap(Spec: Spec, Rng: Rng): { [any]: any }
	local Out = {}
	local Count = Rng.Int(0, Spec.Max :: number)
	local Held = 0
	local Tries = 0
	while Held < Count and Tries < Count * 20 do
		Tries += 1
		local Key = Generate(Spec.Key :: Spec, Rng)
		if Out[Key] == nil then
			Out[Key] = Generate(Spec.Value :: Spec, Rng)
			Held += 1
		end
	end
	return Out
end

Generate = function(Spec: Spec, Rng: Rng): any
	local Kind = Spec.Kind
	if Kind == "Int" then
		return Rng.Int(Spec.Min :: number, Spec.Max :: number)
	elseif Kind == "Float" then
		return Grid(Spec.Min :: number, Spec.Max :: number, Spec.Step :: number, Rng)
	elseif Kind == "F32" then
		return F32((Rng.Next() * 2 - 1) * 10 ^ Rng.Int(-3, 6))
	elseif Kind == "F64" then
		return (Rng.Next() * 2 - 1) * 10 ^ Rng.Int(-6, 12)
	elseif Kind == "Bool" then
		return Rng.Next() < 0.5
	elseif Kind == "Vector" then
		local Min, Max, Step = Spec.Min :: number, Spec.Max :: number, Spec.Step :: number
		return Vector3.new(Grid(Min, Max, Step, Rng), Grid(Min, Max, Step, Rng), Grid(Min, Max, Step, Rng))
	elseif Kind == "Unit" then
		return Vector3.new(Direction(Rng))
	elseif Kind == "Rotation" then
		return RandomFrame(0, 0, 0, Rng)
	elseif Kind == "CFrame" then
		local Min, Max, Step = Spec.Min :: number, Spec.Max :: number, Spec.Step :: number
		return RandomFrame(Grid(Min, Max, Step, Rng), Grid(Min, Max, Step, Rng), Grid(Min, Max, Step, Rng), Rng)
	elseif Kind == "String" then
		return RandomText(Spec.Max :: number, Spec.Exact, Spec.Ascii, Rng)
	elseif Kind == "Buffer" then
		local Count = Rng.Int(0, Spec.Max :: number)
		local Out = buffer.create(Count)
		for Index = 0, Count - 1 do
			buffer.writeu8(Out, Index, Rng.Int(0, 255))
		end
		return Out
	elseif Kind == "Enum" then
		local Names = Spec.Names :: { string }
		return Names[Rng.Int(1, #Names)]
	elseif Kind == "Struct" then
		return GenerateFields(Spec.Fields :: { Field }, {}, Rng)
	elseif Kind == "Union" then
		local Variants = Spec.Variants :: { Variant }
		local Variant = Variants[Rng.Int(1, #Variants)]
		return GenerateFields(Variant.Fields, { Kind = Variant.Name }, Rng)
	elseif Kind == "List" then
		return GenerateList(Spec, Rng)
	elseif Kind == "Map" then
		return GenerateMap(Spec, Rng)
	elseif Kind == "Optional" then
		return if Rng.Next() < OPTIONAL_NIL then nil else Generate(Spec.Inner :: Spec, Rng)
	elseif Kind == "Instance" then
		assert(#Parts > 0, "Tests: an Instance field needs parts; call UseParts first")
		return Parts[Rng.Int(1, #Parts)]
	end
	error(`Tests: no spec kind {Kind}`)
end

local Pools: { [Event]: { Message } } = {}
local Largests: { [Event]: Message } = {}

local function Pool(Event: Event): { Message }
	local Built = Pools[Event]
	if Built then
		return Built
	end
	local Index = table.find(Events, Event) :: number
	local Rng = NewRng(SEED + Index * 7919)
	local Count = #Event.Fields
	Built = {}
	for Entry = 1, POOL_SIZE do
		local Previous = Built[Entry - 1]
		local Message: Message = { n = Count }
		if Event.Delta and Previous then
			local Changed = Rng.Int(1, Count)
			for Position = 1, Count do
				Message[Position] = if Position == Changed
					then Generate(Event.Fields[Position].Spec, Rng)
					else Previous[Position]
			end
		else
			for Position, Field in Event.Fields do
				Message[Position] = Generate(Field.Spec, Rng)
			end
		end
		Built[Entry] = Message
	end
	Pools[Event] = Built
	return Built
end

local function Cost(Spec: Spec): number
	local Kind = Spec.Kind
	if Kind == "Bool" or Kind == "Enum" or Kind == "Instance" then
		return 1
	elseif Kind == "Int" or Kind == "Float" or Kind == "F32" or Kind == "Unit" then
		return 4
	elseif Kind == "F64" or Kind == "Rotation" then
		return 8
	elseif Kind == "Vector" then
		return 12
	elseif Kind == "CFrame" then
		return 20
	elseif Kind == "String" or Kind == "Buffer" then
		return Spec.Max :: number
	elseif Kind == "Struct" then
		local Total = 0
		for _, Field in Spec.Fields :: { Field } do
			Total += Cost(Field.Spec)
		end
		return Total
	elseif Kind == "Union" then
		local Most = 0
		for _, Variant in Spec.Variants :: { Variant } do
			Most = math.max(Most, Cost({ Kind = "Struct", Fields = Variant.Fields }))
		end
		return 1 + Most
	elseif Kind == "List" then
		return (Spec.Max :: number) * Cost(Spec.Item :: Spec)
	elseif Kind == "Map" then
		return (Spec.Max :: number) * (Cost(Spec.Key :: Spec) + Cost(Spec.Value :: Spec))
	elseif Kind == "Optional" then
		return Cost(Spec.Inner :: Spec)
	end
	error(`Tests: no spec kind {Kind}`)
end

local GenerateLargest: (Spec: Spec, Rng: Rng) -> any

local function LargestFields(List: { Field }, Out: { [string]: any }, Rng: Rng): { [string]: any }
	for _, Field in List do
		Out[Field.Name] = GenerateLargest(Field.Spec, Rng)
	end
	return Out
end

local function Distinct(Item: Spec, Count: number, Rng: Rng): { any }
	local Seen: { [any]: boolean } = {}
	local Out = {}
	local Tries = 0
	while #Out < Count and Tries < Count * 50 do
		Tries += 1
		local Value = GenerateLargest(Item, Rng)
		if not Seen[Value] then
			Seen[Value] = true
			table.insert(Out, Value)
		end
	end
	return Out
end

GenerateLargest = function(Spec: Spec, Rng: Rng): any
	local Kind = Spec.Kind
	if Kind == "String" then
		return RandomText(Spec.Max :: number, true, Spec.Ascii, Rng)
	elseif Kind == "Buffer" then
		local Out = buffer.create(Spec.Max :: number)
		for Index = 0, buffer.len(Out) - 1 do
			buffer.writeu8(Out, Index, Rng.Int(0, 255))
		end
		return Out
	elseif Kind == "Struct" then
		return LargestFields(Spec.Fields :: { Field }, {}, Rng)
	elseif Kind == "Union" then
		local Chosen: Variant? = nil
		local Most = -1
		for _, Variant in Spec.Variants :: { Variant } do
			local Price = Cost({ Kind = "Struct", Fields = Variant.Fields })
			if Price > Most then
				Chosen, Most = Variant, Price
			end
		end
		local Variant = Chosen :: Variant
		return LargestFields(Variant.Fields, { Kind = Variant.Name }, Rng)
	elseif Kind == "List" then
		local Item, Max = Spec.Item :: Spec, Spec.Max :: number
		if Spec.Distinct then
			local Out = Distinct(Item, Max, Rng)
			if Spec.Sorted then
				table.sort(Out)
			end
			return Out
		end
		local Out = table.create(Max)
		for Index = 1, Max do
			Out[Index] = GenerateLargest(Item, Rng)
		end
		return Out
	elseif Kind == "Map" then
		local Out = {}
		for _, Key in Distinct(Spec.Key :: Spec, Spec.Max :: number, Rng) do
			Out[Key] = GenerateLargest(Spec.Value :: Spec, Rng)
		end
		return Out
	elseif Kind == "Optional" then
		return GenerateLargest(Spec.Inner :: Spec, Rng)
	end
	return Generate(Spec, Rng)
end

local function Largest(Event: Event): Message
	local Built = Largests[Event]
	if Built then
		return Built
	end
	local Rng = NewRng(SEED + (table.find(Events, Event) :: number) * 104729)
	local Message: Message = { n = #Event.Fields }
	for Position, Field in Event.Fields do
		Message[Position] = GenerateLargest(Field.Spec, Rng)
	end
	Largests[Event] = Message
	return Message
end

local function VariantFields(Spec: Spec, Name: any): { Field }?
	for _, Variant in Spec.Variants :: { Variant } do
		if Variant.Name == Name then
			return Variant.Fields
		end
	end
	return nil
end

local function ToColumns(Item: Spec, Rows: { { [string]: any } }, Deep: boolean?): { [string]: any }
	local Columns: { [string]: any } = {}
	for _, Field in Item.Fields :: { Field } do
		local Column = table.create(#Rows)
		for Index, Row in Rows do
			Column[Index] = Row[Field.Name]
		end
		if Deep and Field.Spec.Kind == "Struct" then
			Columns[Field.Name] = ToColumns(Field.Spec, Column, true)
		else
			Columns[Field.Name] = Column
		end
	end
	return Columns
end

local function ShapeValue(Spec: Spec, Value: any, Form: Form): any
	if Value == nil then
		return nil
	end
	local Kind = Spec.Kind
	if Kind == "Buffer" then
		return if Form.BufferAsString then buffer.tostring(Value) else Value
	elseif Kind == "Struct" or Kind == "Union" then
		local Fields = if Kind == "Struct" then Spec.Fields :: { Field } else VariantFields(Spec, Value.Kind) or {}
		local Out = if Kind == "Union" then { Kind = Value.Kind } else {}
		for _, Field in Fields do
			Out[Field.Name] = ShapeValue(Field.Spec, Value[Field.Name], Form)
		end
		return Out
	elseif Kind == "List" then
		local Out: { any } = {}
		for Index, Item in Value do
			Out[Index] = ShapeValue(Spec.Item :: Spec, Item, Form)
		end
		return if Spec.Columns and Form.Columns
			then ToColumns(Spec.Item :: Spec, Out, Form.DeepColumns)
			else Out
	elseif Kind == "Map" then
		local Out = {}
		for Key, Item in Value do
			Out[Key] = ShapeValue(Spec.Value :: Spec, Item, Form)
		end
		return Out
	elseif Kind == "Optional" then
		return ShapeValue(Spec.Inner :: Spec, Value, Form)
	end
	return Value
end

local function Shape(Event: Event, Message: Message, Form: Form): Message
	local Out: Message = { n = Message.n }
	for Position, Field in Event.Fields do
		Out[Position] = ShapeValue(Field.Spec, Message[Position], Form)
	end
	return Out
end

local function Near(Sent: number, Delivered: any, Tolerance: number): boolean
	return type(Delivered) == "number" and math.abs(Sent - Delivered) <= Tolerance + math.abs(Sent) * RELATIVE_SLACK
end

local function AngleBetween(A: Vector3, B: Vector3): number
	local CX = A.Y * B.Z - A.Z * B.Y
	local CY = A.Z * B.X - A.X * B.Z
	local CZ = A.X * B.Y - A.Y * B.X
	local Dot = A.X * B.X + A.Y * B.Y + A.Z * B.Z
	return math.deg(math.atan2(math.sqrt(CX * CX + CY * CY + CZ * CZ), Dot))
end

local function RotationBetween(A: CFrame, B: CFrame): number
	local _, _, _, A00, A01, A02, A10, A11, A12, A20, A21, A22 = A:GetComponents()
	local _, _, _, B00, B01, B02, B10, B11, B12, B20, B21, B22 = B:GetComponents()
	local Trace = A00 * B00
		+ A01 * B01
		+ A02 * B02
		+ A10 * B10
		+ A11 * B11
		+ A12 * B12
		+ A20 * B20
		+ A21 * B21
		+ A22 * B22
	return math.deg(math.acos(math.clamp((Trace - 1) / 2, -1, 1)))
end

local function IsFrame(Value: any): boolean
	return typeof(Value) == "CFrame"
end

local function Unitary(X: number, Y: number, Z: number): boolean
	return math.abs(X * X + Y * Y + Z * Z - 1) <= ROTATION_SLACK
end

local function Proper(Frame: CFrame): boolean
	local _, _, _, A, B, C, D, E, F, G, H, I = Frame:GetComponents()
	local Determinant = A * (E * I - F * H) - B * (D * I - F * G) + C * (D * H - E * G)
	return Unitary(A, B, C)
		and Unitary(D, E, F)
		and Unitary(G, H, I)
		and math.abs(A * D + B * E + C * F) <= ROTATION_SLACK
		and math.abs(A * G + B * H + C * I) <= ROTATION_SLACK
		and math.abs(D * G + E * H + F * I) <= ROTATION_SLACK
		and Determinant > 0
end

local SameValue: (Spec: Spec, Sent: any, Delivered: any, Form: Form) -> boolean

local function SameFields(Fields: { Field }, Sent: { [string]: any }, Delivered: any, Form: Form): boolean
	if type(Delivered) ~= "table" then
		return false
	end
	for _, Field in Fields do
		if not SameValue(Field.Spec, Sent[Field.Name], Delivered[Field.Name], Form) then
			return false
		end
	end
	return true
end

local function SameColumns(Item: Spec, Sent: { any }, Delivered: any, Form: Form): boolean
	if type(Delivered) ~= "table" then
		return false
	end
	for _, Field in Item.Fields :: { Field } do
		local Column = Delivered[Field.Name]
		if Form.DeepColumns and Field.Spec.Kind == "Struct" then
			local Nested = table.create(#Sent)
			for Index, Row in Sent do
				Nested[Index] = Row[Field.Name]
			end
			if not SameColumns(Field.Spec, Nested, Column, Form) then
				return false
			end
		else
			if type(Column) ~= "table" or #Column ~= #Sent then
				return false
			end
			for Index, Row in Sent do
				if not SameValue(Field.Spec, Row[Field.Name], Column[Index], Form) then
					return false
				end
			end
		end
	end
	return true
end

local function SameList(Spec: Spec, Sent: { any }, Delivered: any, Form: Form): boolean
	if type(Delivered) ~= "table" then
		return false
	end
	local Item = Spec.Item :: Spec
	if Spec.Columns and Form.Columns then
		return SameColumns(Item, Sent, Delivered, Form)
	end
	if #Delivered ~= #Sent then
		return false
	end
	for Index, Value in Sent do
		if not SameValue(Item, Value, Delivered[Index], Form) then
			return false
		end
	end
	return true
end

SameValue = function(Spec: Spec, Sent: any, Delivered: any, Form: Form): boolean
	local Kind = Spec.Kind
	if Kind == "Optional" then
		if Sent == nil or Delivered == nil then
			return Sent == nil and Delivered == nil
		end
		return SameValue(Spec.Inner :: Spec, Sent, Delivered, Form)
	elseif Kind == "Float" then
		return Near(Sent, Delivered, (Spec.Step :: number) / 2)
	elseif Kind == "Vector" then
		local Tolerance = (Spec.Step :: number) / 2
		return typeof(Delivered) == "Vector3"
			and Near(Sent.X, Delivered.X, Tolerance)
			and Near(Sent.Y, Delivered.Y, Tolerance)
			and Near(Sent.Z, Delivered.Z, Tolerance)
	elseif Kind == "Unit" then
		return typeof(Delivered) == "Vector3" and AngleBetween(Sent, Delivered) <= (Spec.Degrees :: number) + 0.01
	elseif Kind == "Rotation" then
		return IsFrame(Delivered) and RotationBetween(Sent, Delivered) <= (Spec.Degrees :: number) + 0.05
	elseif Kind == "CFrame" then
		local Tolerance = (Spec.Step :: number) / 2
		return IsFrame(Delivered)
			and Near(Sent.X, Delivered.X, Tolerance)
			and Near(Sent.Y, Delivered.Y, Tolerance)
			and Near(Sent.Z, Delivered.Z, Tolerance)
			and RotationBetween(Sent, Delivered) <= (Spec.Degrees :: number) + 0.05
	elseif Kind == "Buffer" then
		local Bytes = buffer.tostring(Sent)
		return if Form.BufferAsString
			then Delivered == Bytes
			else typeof(Delivered) == "buffer" and buffer.tostring(Delivered) == Bytes
	elseif Kind == "Struct" then
		return SameFields(Spec.Fields :: { Field }, Sent, Delivered, Form)
	elseif Kind == "Union" then
		local Fields = VariantFields(Spec, Sent.Kind)
		return type(Delivered) == "table"
			and Delivered.Kind == Sent.Kind
			and Fields ~= nil
			and SameFields(Fields, Sent, Delivered, Form)
	elseif Kind == "List" then
		return SameList(Spec, Sent, Delivered, Form)
	elseif Kind == "Map" then
		if type(Delivered) ~= "table" then
			return false
		end
		for Key, Value in Sent do
			if not SameValue(Spec.Value :: Spec, Value, Delivered[Key], Form) then
				return false
			end
		end
		for Key in Delivered do
			if Sent[Key] == nil then
				return false
			end
		end
		return true
	end
	return Sent == Delivered
end

local function Same(Event: Event, Sent: Message, Delivered: Message, Form: Form): boolean
	for Position, Field in Event.Fields do
		if not SameValue(Field.Spec, Sent[Position], Delivered[Position], Form) then
			return false
		end
	end
	return true
end

local ValidValue: (Spec: Spec, Value: any, Form: Form) -> boolean

local function Within(Value: any, Min: number, Max: number, Slack: number): boolean
	return type(Value) == "number" and Value >= Min - Slack and Value <= Max + Slack
end

local function ValidFields(Fields: { Field }, Value: any, Form: Form): boolean
	if type(Value) ~= "table" then
		return false
	end
	for _, Field in Fields do
		if not ValidValue(Field.Spec, Value[Field.Name], Form) then
			return false
		end
	end
	return true
end

local function ValidColumns(Item: Spec, Value: any, Max: number, Count: number?, Form: Form): (boolean, number?)
	if type(Value) ~= "table" then
		return false, Count
	end
	local Current = Count
	for _, Field in Item.Fields :: { Field } do
		local Column = Value[Field.Name]
		if Form.DeepColumns and Field.Spec.Kind == "Struct" then
			local Ok, NextCount = ValidColumns(Field.Spec, Column, Max, Current, Form)
			if not Ok then
				return false, Current
			end
			Current = NextCount
		else
			if type(Column) ~= "table" or #Column > Max or (Current and #Column ~= Current) then
				return false, Current
			end
			Current = #Column
			for _, Entry in Column do
				if not ValidValue(Field.Spec, Entry, Form) then
					return false, Current
				end
			end
		end
	end
	return true, Current
end

local function ValidList(Spec: Spec, Value: any, Form: Form): boolean
	if type(Value) ~= "table" then
		return false
	end
	local Item = Spec.Item :: Spec
	local Max = Spec.Max :: number
	if Spec.Columns and Form.Columns then
		local Ok = ValidColumns(Item, Value, Max, nil, Form)
		return Ok
	end
	if #Value > Max or (Spec.Exact and #Value ~= Max) then
		return false
	end
	local Seen: { [any]: boolean } = {}
	for Index, Entry in Value do
		if not ValidValue(Item, Entry, Form) then
			return false
		end
		if Spec.Sorted and Index > 1 and Value[Index - 1] > Entry then
			return false
		end
		if Spec.Distinct then
			if Seen[Entry] then
				return false
			end
			Seen[Entry] = true
		end
	end
	return true
end

ValidValue = function(Spec: Spec, Value: any, Form: Form): boolean
	local Kind = Spec.Kind
	if Kind == "Optional" then
		return Value == nil or ValidValue(Spec.Inner :: Spec, Value, Form)
	elseif Kind == "Int" then
		return Within(Value, Spec.Min :: number, Spec.Max :: number, 0) and Value == math.floor(Value)
	elseif Kind == "Float" then
		return Within(Value, Spec.Min :: number, Spec.Max :: number, Spec.Step :: number)
	elseif Kind == "F32" or Kind == "F64" then
		return type(Value) == "number"
	elseif Kind == "Bool" then
		return type(Value) == "boolean"
	elseif Kind == "Vector" then
		local Min, Max, Step = Spec.Min :: number, Spec.Max :: number, Spec.Step :: number
		return typeof(Value) == "Vector3"
			and Within(Value.X, Min, Max, Step)
			and Within(Value.Y, Min, Max, Step)
			and Within(Value.Z, Min, Max, Step)
	elseif Kind == "Unit" then
		return typeof(Value) == "Vector3"
			and math.abs(math.sqrt(Value.X * Value.X + Value.Y * Value.Y + Value.Z * Value.Z) - 1) <= UNIT_SLACK
	elseif Kind == "Rotation" then
		return IsFrame(Value)
			and Within(Value.X, 0, 0, ORIGIN_SLACK)
			and Within(Value.Y, 0, 0, ORIGIN_SLACK)
			and Within(Value.Z, 0, 0, ORIGIN_SLACK)
			and Proper(Value)
	elseif Kind == "CFrame" then
		local Min, Max, Step = Spec.Min :: number, Spec.Max :: number, Spec.Step :: number
		return IsFrame(Value)
			and Within(Value.X, Min, Max, Step)
			and Within(Value.Y, Min, Max, Step)
			and Within(Value.Z, Min, Max, Step)
			and Proper(Value)
	elseif Kind == "String" then
		if type(Value) ~= "string" then
			return false
		end
		local Max = Spec.Max :: number
		local Fits = if Spec.Exact then #Value == Max else #Value <= Max
		return Fits and not (Spec.Ascii and string.find(Value, "[\128-\255]") ~= nil)
	elseif Kind == "Buffer" then
		if Form.BufferAsString then
			return type(Value) == "string" and #Value <= (Spec.Max :: number)
		end
		return typeof(Value) == "buffer" and buffer.len(Value) <= (Spec.Max :: number)
	elseif Kind == "Enum" then
		return type(Value) == "string" and table.find(Spec.Names :: { string }, Value) ~= nil
	elseif Kind == "Struct" then
		return ValidFields(Spec.Fields :: { Field }, Value, Form)
	elseif Kind == "Union" then
		local Fields = if type(Value) == "table" then VariantFields(Spec, Value.Kind) else nil
		return Fields ~= nil and ValidFields(Fields, Value, Form)
	elseif Kind == "List" then
		return ValidList(Spec, Value, Form)
	elseif Kind == "Map" then
		if type(Value) ~= "table" then
			return false
		end
		local Count = 0
		for Key, Entry in Value do
			Count += 1
			if not ValidValue(Spec.Key :: Spec, Key, Form) or not ValidValue(Spec.Value :: Spec, Entry, Form) then
				return false
			end
		end
		return Count <= (Spec.Max :: number)
	elseif Kind == "Instance" then
		return Value == nil or (typeof(Value) == "Instance" and (Value :: Instance):IsA(Spec.Class :: string))
	end
	return false
end

local function Valid(Event: Event, Message: Message, Form: Form): boolean
	for Position, Field in Event.Fields do
		if not ValidValue(Field.Spec, Message[Position], Form) then
			return false
		end
	end
	return true
end

local function UseParts(List: { any })
	Parts = List
	table.clear(Pools)
	table.clear(Largests)
end

local function GetParts(): { any }
	return Parts
end

local function Schedule(From: { Event }, Length: number): { Event }
	local Out: { Event } = {}
	for Index = 1, Length do
		Out[Index] = From[(Index - 1) % #From + 1]
	end
	return Out
end

return {
	Events = Events,
	ByName = ByName,
	Pool = Pool,
	Largest = Largest,
	Shape = Shape,
	Same = Same,
	Valid = Valid,
	Schedule = Schedule,
	UseParts = UseParts,
	Parts = GetParts,
}
