--!strict

--[=[
	QuickNet: the 100 events of Tests through QuickNet, for the Benchmark and Attack runs. Each
	field is in QuickNet's smallest type that holds its range and step: F16, which rounds, where
	its spacing at the largest value is within the step, F32 elsewhere, an I16 vector for whole
	numbers, F32 positions with FX16 rotations for CFrames, StringLong for text past 255 bytes,
	and Instance, which names no class, for a part. A union is a struct of its tag and every
	variant's fields, each optional, since QuickNet cannot union tables. QuickNet changes a schema
	table it is given, so each struct is made fresh by a function wherever it is used.

	Each event's rate limit is UNLIMITED_CALLS calls in WINDOW_SECONDS seconds, which turns it
	off, and fetch.sh raises QuickNet's MaxCallsPerFrame and MaxPacketSize, so the Attack run meets
	QuickNet with its limits raised.

	Return type: the QuickNet Library
--]=]

local Adapter = require("./Adapter")
local Tests = require("../Tests")

local QuickNet = require("../Vendor/quicknet") :: any

local D = QuickNet.Data

local UNLIMITED_CALLS = 1000000000
local WINDOW_SECONDS = 30

local U8, U16, U32 = D.NumberU8, D.NumberU16, D.NumberU32
local I8, I16, I32 = D.NumberI8, D.NumberI16, D.NumberI32
local F16, F32, F64 = D.NumberF16, D.NumberF32, D.NumberF64
local BOOL, TEXT, LONG_TEXT = D.Boolean, D.String, D.StringLong
local WORLD, NEAR, GRID = D.Vector3F32, D.Vector3F16, D.Vector3I16
local POSE, TURN = D.CFrameF32FX16, D.CFrameI16FX16
local PART = D.Instance
local Opt = D.optional

local function Team(): any
	return D.literal("Red", "Blue", "Green", "Yellow")
end

local function Stance(): any
	return D.literal("Standing", "Crouching", "Prone", "Sliding", "Airborne")
end

local function Damage(): any
	return D.literal("Physical", "Fire", "Ice", "Lightning", "Poison", "True")
end

local function Emote(): any
	return D.literal("Wave", "Dance", "Point", "Cheer", "Sit", "Laugh")
end

local function Vitals(): any
	return { Health = U16, Shield = U16, Stamina = F16 }
end

local function Item(): any
	return {
		Id = U16,
		Kind = D.literal("Weapon", "Armor", "Consumable", "Material", "Quest", "Cosmetic"),
		Rarity = D.literal("Common", "Uncommon", "Rare", "Epic", "Legendary"),
		Count = U16,
		Durability = Opt(F16),
	}
end

local function Slot(): any
	return { Index = U8, Item = Opt(Item()) }
end

local function Hit(): any
	return { Target = U16, Amount = U16, Kind = Damage(), Critical = BOOL, At = WORLD }
end

local function Modifier(): any
	return { Stat = U8, Amount = F32, Seconds = Opt(F32) }
end

local function Score(): any
	return { Player = U32, Kills = U16, Deaths = U16, Assists = U16, Points = I32, Team = Team() }
end

local function Ability(): any
	return {
		Kind = D.literal("Dash", "Blink", "Shield", "Heal", "Summon"),
		Direction = Opt(NEAR),
		To = Opt(WORLD),
		Seconds = Opt(F16),
		Target = Opt(U16),
		Amount = Opt(U16),
		Creature = Opt(U8),
		At = Opt(WORLD),
		Count = Opt(U8),
	}
end

local function Interaction(): any
	return {
		Kind = D.literal("Door", "Lever", "Chest", "Talk"),
		Id = Opt(U16),
		Open = Opt(BOOL),
		State = Opt(U8),
		Npc = Opt(U16),
		Line = Opt(U8),
	}
end

local function Change(): any
	return {
		Kind = D.literal("Added", "Removed", "Moved", "Split"),
		Item = Opt(Item()),
		Slot = Opt(U8),
		From = Opt(U8),
		To = Opt(U8),
		Count = Opt(U16),
	}
end

local SCHEMAS: { [string]: { any } } = {
	Move = { NEAR, BOOL, U16 },
	Look = { F32, F16 },
	Aim = { WORLD, NEAR, BOOL },
	Jump = { U16 },
	Crouch = { BOOL },
	SetStance = { Stance() },
	Footstep = { WORLD, U8, BOOL },
	Interact = { Interaction() },
	PlayEmote = { Emote() },
	Ping = { F64, U32 },
	Teleport = { POSE },
	Camera = { POSE, F32 },

	Fire = { U16, WORLD, NEAR, U32 },
	HitReport = { { Hit() } },
	Melee = { PART, U8, BOOL },
	Reload = { U16, U16 },
	SwitchWeapon = { U8 },
	CastAbility = { Ability(), U16 },
	CancelAbility = { U16 },
	Block = { BOOL, Opt(NEAR) },
	Parry = { PART, F16 },
	Grenade = { WORLD, WORLD, F16, U8 },
	Projectiles = { { { Id = U32, Origin = WORLD, Velocity = WORLD, Kind = U8 } } },
	Explosion = { WORLD, F16, { Hit() } },
	Knockback = { PART, WORLD },
	Effects = { U16, { Modifier() } },
	Revive = { PART },
	Downed = { Opt(U16), Damage() },
	Spectate = { Opt(U16) },
	Mark = { WORLD, U8, Opt(TEXT) },

	Equip = { U8 },
	Unequip = { U8 },
	MoveItem = { Change() },
	UseItem = { U8, Opt(U16) },
	DropItem = { U8, U16, WORLD },
	PickUp = { { U32 } },
	Craft = { U16, U8, { Slot() } },
	Buy = { U16, U16, U8 },
	Sell = { { [U8] = U16 } },
	Trade = { U32, { Item() }, U32, BOOL },
	Inventory = { { Slot() } },
	Loadout = { Opt(Item()), Opt(Item()), { Item() }, { [U8] = Item() } },
	Wallet = { U32, U32, { [TEXT] = U32 } },
	Repair = { { U8 } },
	Salvage = { U8, { BOOL } },

	Chat = { D.literal("All", "Team", "Party", "Whisper", "System"), TEXT, Opt(U32) },
	Typing = { BOOL },
	PartyInvite = { U32 },
	PartyAnswer = { U32, BOOL },
	Party = { { U32 }, U32, Opt(TEXT) },
	Friend = { U32, BOOL },
	ReportPlayer = { U32, U8, Opt(LONG_TEXT) },
	Voice = { D.Buffer, U16 },
	Gesture = { Emote(), Opt(U16) },
	Nameplate = { TEXT, U32 },
	Guild = { TEXT, TEXT, { [U32] = U8 } },
	Whisper = { U32, TEXT },
	BlockPlayer = { U32, BOOL },

	Place = { U16, POSE },
	RemovePieces = { { U32 } },
	Paint = { U32, U32, U8 },
	Terrain = { { { X = I16, Z = I16, Height = F32, Material = U8 } } },
	Door = { PART, BOOL },
	Drive = { F16, F16, BOOL, BOOL },
	Seat = { U16, U8 },
	VehicleState = { POSE, WORLD, { F16 } },
	Waypoints = { { WORLD } },
	Scan = { WORLD, F16, { U16 } },
	Harvest = { U32, U16, U8 },
	Plant = { U16, WORLD, TURN },
	WeatherVote = { U8 },
	Blueprint = { TEXT, { { Kind = U16, At = NEAR, Turn = TURN, Color = U8 } } },

	Snapshot = {
		{ { Id = U16, At = WORLD, Facing = NEAR, Team = Team(), Vitals = Vitals(), Stance = Stance() } },
		U32,
	},
	State = { WORLD, WORLD, Vitals(), Stance(), Opt(U16), { Modifier() } },
	Scoreboard = { { Score() }, U16, F32 },
	Quests = { { { Id = U16, Step = U8, Progress = { U16 }, Done = BOOL } } },
	Settings = { F32, F32, F32, U8, BOOL, { [TEXT] = U16 } },
	Progress = { { [U8] = U16 }, U32, { U8 } },
	MapChunk = { I16, I16, { F32 }, { U8 } },
	Leaderboard = { { [U32] = Score() } },
	Achievements = { { U16 }, { [U16] = F16 } },
	Minimap = { { { At = GRID, Kind = U8, Team = Opt(Team()) } } },
	Replay = { { { Time = F64, Pose = POSE } } },
	Telemetry = { F32, F32, F32, TEXT, { BOOL } },

	Heartbeat = { U32, F64 },
	Ready = { BOOL, U16 },
	Vote = { U8 },
	KickPlayer = { U32, Opt(TEXT) },
	Command = { TEXT, { TEXT } },
	Purchase = { U32, TEXT },
	Tutorial = { U8, BOOL },
	SavePreset = { TEXT, { U16 } },
	BugReport = { LONG_TEXT, Opt(LONG_TEXT), U8 },
	Analytics = { TEXT, { [TEXT] = F64 } },
	Cursor = { F32, F32 },
	Select = { { U16 } },
	Order = { { U16 }, WORLD, U8 },
	Formation = { { [U16] = NEAR } },
	Signal = { I32, I8 },
	Clock = { F64, F32, U32 },
}

local Fire: { [string]: (Message: Tests.Message) -> () } = {}
local Targets: { [string]: any } = {}

for _, Event in Tests.Events do
	local Schema = assert(SCHEMAS[Event.Name], `QuickNet: no schema for {Event.Name}`)
	local Target = QuickNet:register(Event.Name, table.unpack(Schema)):SetRateLimit(UNLIMITED_CALLS, WINDOW_SECONDS)
	if not Event.Reliable then
		Target:Unreliable()
	end
	local Values = Adapter.Positions(Event)
	Targets[Event.Name] = Target
	Fire[Event.Name] = function(Message: Tests.Message)
		Target:FireServer(Values(Message))
	end
end

local Library: Adapter.Library = {
	Form = {},
	Fire = Fire,
	On = function(Event: string, Handler: (Player, ...any) -> ())
		Targets[Event].OnServerEvent:Connect(Handler)
	end,
}

return Library
