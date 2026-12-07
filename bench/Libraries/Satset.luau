--!strict

--[=[
	Satset: the 100 events of Tests through Satset, for the Benchmark and Attack runs. Each field
	is in Satset's smallest type that holds its range and step: a quantized vector (an i16 a
	component across the range) where its spacing is within the step, f16, which rounds, where
	its spacing at the largest value is within the step, f32 elsewhere, and string16 for text
	past 255 bytes. Satset has no buffer type, so a buffer goes as a string16 and its form has
	BufferAsString set, no union, so a union is a struct of its tag and every variant's fields,
	each optional, and no Instance, so PART, a type of the bench's own, sends a part as its index
	in Tests.Parts in a u16 and reads it back as that part, or nil for an index with no part.

	A packet's data is a table of named fields. Fire reuses one such table per event and sets
	its fields from the message on each call, as Satset encodes it before fireServer returns.

	Return type: the Satset Library
--]=]

local Adapter = require("./Adapter")
local Tests = require("../Tests")

local Satset = require("../Vendor/satset") :: any

local T = Satset.Types
local Struct = Satset.struct
local Opt, List, Map, Enum = T.optional, T.array, T.map, T.enum

local U8, U16, U32 = T.u8, T.u16, T.u32
local I8, I16, I32 = T.i8, T.i16, T.i32
local F16, F32, F64 = T.f16, T.f32, T.f64
local BOOL, TEXT, LONG_TEXT = T.bool, T.string8, T.string16
local WORLD, POSE = T.Vector3, T.CFrame
local UNIT = T.Vector3Quantized(1)

local PartIndex: { [Instance]: number } = {}

local function IndexOf(Part: Instance): number
	if next(PartIndex) == nil then
		for Index, Each in Tests.Parts() do
			PartIndex[Each] = Index
		end
	end
	return assert(PartIndex[Part], "Satset: the part is not in Tests.Parts")
end

local PART = {
	read = function(Buffer: buffer, Cursor: number): Instance?
		return Tests.Parts()[buffer.readu16(Buffer, Cursor)]
	end,
	write = function(Buffer: buffer, Cursor: number, Part: Instance)
		buffer.writeu16(Buffer, Cursor, IndexOf(Part))
	end,
	size = 2,
	getSize = function(): number
		return 2
	end,
	isFixed = true,
}

local TEAM = Enum({ "Red", "Blue", "Green", "Yellow" })
local STANCE = Enum({ "Standing", "Crouching", "Prone", "Sliding", "Airborne" })
local DAMAGE = Enum({ "Physical", "Fire", "Ice", "Lightning", "Poison", "True" })
local EMOTE = Enum({ "Wave", "Dance", "Point", "Cheer", "Sit", "Laugh" })

local VITALS = Struct({ Health = U16, Shield = U16, Stamina = F16 })
local ITEM = Struct({
	Id = U16,
	Kind = Enum({ "Weapon", "Armor", "Consumable", "Material", "Quest", "Cosmetic" }),
	Rarity = Enum({ "Common", "Uncommon", "Rare", "Epic", "Legendary" }),
	Count = U16,
	Durability = Opt(F16),
})
local SLOT = Struct({ Index = U8, Item = Opt(ITEM) })
local UNIT_STATE = Struct({ Id = U16, At = WORLD, Facing = UNIT, Team = TEAM, Vitals = VITALS, Stance = STANCE })
local HIT = Struct({ Target = U16, Amount = U16, Kind = DAMAGE, Critical = BOOL, At = WORLD })
local MODIFIER = Struct({ Stat = U8, Amount = F32, Seconds = Opt(F32) })
local PROJECTILE = Struct({ Id = U32, Origin = WORLD, Velocity = WORLD, Kind = U8 })
local SCORE = Struct({ Player = U32, Kills = U16, Deaths = U16, Assists = U16, Points = I32, Team = TEAM })
local CELL = Struct({ X = I16, Z = I16, Height = F32, Material = U8 })
local QUEST = Struct({ Id = U16, Step = U8, Progress = List(U16), Done = BOOL })
local PIECE = Struct({ Kind = U16, At = T.Vector3Quantized(256), Turn = POSE, Color = U8 })
local MARKER = Struct({ At = T.Vector3Quantized(2048), Kind = U8, Team = Opt(TEAM) })
local MOMENT = Struct({ Time = F64, Pose = POSE })

local ABILITY = Struct({
	Kind = Enum({ "Dash", "Blink", "Shield", "Heal", "Summon" }),
	Direction = Opt(UNIT),
	To = Opt(WORLD),
	Seconds = Opt(F16),
	Target = Opt(U16),
	Amount = Opt(U16),
	Creature = Opt(U8),
	At = Opt(WORLD),
	Count = Opt(U8),
})
local INTERACTION = Struct({
	Kind = Enum({ "Door", "Lever", "Chest", "Talk" }),
	Id = Opt(U16),
	Open = Opt(BOOL),
	State = Opt(U8),
	Npc = Opt(U16),
	Line = Opt(U8),
})
local CHANGE = Struct({
	Kind = Enum({ "Added", "Removed", "Moved", "Split" }),
	Item = Opt(ITEM),
	Slot = Opt(U8),
	From = Opt(U8),
	To = Opt(U8),
	Count = Opt(U16),
})

local TYPES: { [string]: { any } } = {
	Move = { UNIT, BOOL, U16 },
	Look = { F32, F16 },
	Aim = { WORLD, UNIT, BOOL },
	Jump = { U16 },
	Crouch = { BOOL },
	SetStance = { STANCE },
	Footstep = { T.Vector3Quantized(2048), U8, BOOL },
	Interact = { INTERACTION },
	PlayEmote = { EMOTE },
	Ping = { F64, U32 },
	Teleport = { POSE },
	Camera = { POSE, F32 },

	Fire = { U16, WORLD, UNIT, U32 },
	HitReport = { List(HIT) },
	Melee = { PART, U8, BOOL },
	Reload = { U16, U16 },
	SwitchWeapon = { U8 },
	CastAbility = { ABILITY, U16 },
	CancelAbility = { U16 },
	Block = { BOOL, Opt(UNIT) },
	Parry = { PART, F16 },
	Grenade = { WORLD, WORLD, F16, U8 },
	Projectiles = { List(PROJECTILE) },
	Explosion = { WORLD, F16, List(HIT) },
	Knockback = { PART, WORLD },
	Effects = { U16, List(MODIFIER) },
	Revive = { PART },
	Downed = { Opt(U16), DAMAGE },
	Spectate = { Opt(U16) },
	Mark = { WORLD, U8, Opt(TEXT) },

	Equip = { U8 },
	Unequip = { U8 },
	MoveItem = { CHANGE },
	UseItem = { U8, Opt(U16) },
	DropItem = { U8, U16, WORLD },
	PickUp = { List(U32) },
	Craft = { U16, U8, List(SLOT) },
	Buy = { U16, U16, U8 },
	Sell = { Map(U8, U16) },
	Trade = { U32, List(ITEM), U32, BOOL },
	Inventory = { List(SLOT) },
	Loadout = { Opt(ITEM), Opt(ITEM), List(ITEM), Map(U8, ITEM) },
	Wallet = { U32, U32, Map(TEXT, U32) },
	Repair = { List(U8) },
	Salvage = { U8, List(BOOL) },

	Chat = { Enum({ "All", "Team", "Party", "Whisper", "System" }), TEXT, Opt(U32) },
	Typing = { BOOL },
	PartyInvite = { U32 },
	PartyAnswer = { U32, BOOL },
	Party = { List(U32), U32, Opt(TEXT) },
	Friend = { U32, BOOL },
	ReportPlayer = { U32, U8, Opt(LONG_TEXT) },
	Voice = { LONG_TEXT, U16 },
	Gesture = { EMOTE, Opt(U16) },
	Nameplate = { TEXT, U32 },
	Guild = { TEXT, TEXT, Map(U32, U8) },
	Whisper = { U32, TEXT },
	BlockPlayer = { U32, BOOL },

	Place = { U16, POSE },
	RemovePieces = { List(U32) },
	Paint = { U32, U32, U8 },
	Terrain = { List(CELL) },
	Door = { PART, BOOL },
	Drive = { F16, F16, BOOL, BOOL },
	Seat = { U16, U8 },
	VehicleState = { POSE, WORLD, List(F16) },
	Waypoints = { List(T.Vector3Quantized(2048)) },
	Scan = { WORLD, F16, List(U16) },
	Harvest = { U32, U16, U8 },
	Plant = { U16, WORLD, POSE },
	WeatherVote = { U8 },
	Blueprint = { TEXT, List(PIECE) },

	Snapshot = { List(UNIT_STATE), U32 },
	State = { WORLD, T.Vector3Quantized(200), VITALS, STANCE, Opt(U16), List(MODIFIER) },
	Scoreboard = { List(SCORE), U16, F32 },
	Quests = { List(QUEST) },
	Settings = { F32, F32, F32, U8, BOOL, Map(TEXT, U16) },
	Progress = { Map(U8, U16), U32, List(U8) },
	MapChunk = { I16, I16, List(F32), List(U8) },
	Leaderboard = { Map(U32, SCORE) },
	Achievements = { List(U16), Map(U16, F16) },
	Minimap = { List(MARKER) },
	Replay = { List(MOMENT) },
	Telemetry = { F32, F32, F32, TEXT, List(BOOL) },

	Heartbeat = { U32, F64 },
	Ready = { BOOL, U16 },
	Vote = { U8 },
	KickPlayer = { U32, Opt(TEXT) },
	Command = { TEXT, List(TEXT) },
	Purchase = { U32, TEXT },
	Tutorial = { U8, BOOL },
	SavePreset = { TEXT, List(U16) },
	BugReport = { LONG_TEXT, Opt(LONG_TEXT), U8 },
	Analytics = { TEXT, Map(TEXT, F64) },
	Cursor = { F32, F32 },
	Select = { List(U16) },
	Order = { List(U16), WORLD, U8 },
	Formation = { Map(U16, T.Vector3Quantized(50)) },
	Signal = { I32, I8 },
	Clock = { F64, F32, U32 },
}

Satset.start()

local Fire: { [string]: (Message: Tests.Message) -> () } = {}
local Packets: { [string]: any } = {}
local Pickers: { [string]: (Values: { [any]: any }) -> ...any } = {}

for _, Event in Tests.Events do
	local Types = assert(TYPES[Event.Name], `Satset: no types for {Event.Name}`)
	local Names: { string } = {}
	local Schema: { [string]: any } = {}
	for Position, Field in Event.Fields do
		Names[Position] = Field.Name
		Schema[Field.Name] = Types[Position]
	end
	local Packet = Satset.definePacket({ name = Event.Name, schema = Schema, reliable = Event.Reliable })
	local Payload: { [string]: any } = {}
	local Count = #Names
	Packets[Event.Name] = Packet
	Pickers[Event.Name] = Adapter.Picker(Names)
	Fire[Event.Name] = function(Message: Tests.Message)
		for Position = 1, Count do
			Payload[Names[Position]] = Message[Position]
		end
		Packet:fireServer(Payload)
	end
end

local Library: Adapter.Library = {
	Form = { BufferAsString = true },
	Fire = Fire,
	On = function(Event: string, Handler: (Player, ...any) -> ())
		local Values = Pickers[Event]
		Packets[Event]:listenServer(function(Player: Player, Payload: { [string]: any })
			Handler(Player, Values(Payload))
		end)
	end,
}

return Library
