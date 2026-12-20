--!strict

--[=[
	IonSchema: the 100 events of Tests expressed in Ion v0.2's codecs, plus the shared Library
	adapter used by both runtime Ion (`Ion.luau`) and AOT-compiled Ion (`IonAOT.luau`). Each field
	uses Ion's smallest codec that satisfies its range and step: Ion.range (<= 16 bits), Ion.vec3Q
	(6B or 4B packed), Ion.rot32 (4B), Ion.cframeQ, Ion.tagged with "Kind", Ion.soaColumns for
	@soa lists, Ion.fixedArray for exact-length lists, and Ion.u16 for BasePart indices (converted
	to/from Tests.Parts in the adapter, as Ion has no Instance codec).

	Return type: module table with BuildSchema and BuildLibrary
	Example usage:
		local Library = IonSchema.BuildLibrary(Ion, "Ion", "Bench", nil)
--]=]

local Adapter = require("./Adapter")
local Tests = require("../Tests")

local PART_EVENTS: { [string]: boolean } = {
	Melee = true,
	Parry = true,
	Knockback = true,
	Revive = true,
	Door = true,
}

local function BuildSchema(Ion: any): { [string]: any }
	local U8, U16, U32 = Ion.u8, Ion.u16, Ion.u32
	local I8, I16, I32 = Ion.i8, Ion.i16, Ion.i32
	local F32, F64 = Ion.f32, Ion.f64
	local BOOL = Ion.bool
	local Opt, List, FixedList, Map = Ion.opt, Ion.array, Ion.fixedArray, Ion.map
	local Range, Struct, Tagged, Enum = Ion.range, Ion.struct, Ion.tagged, Ion.enum
	local Str, Bytes, SoAColumns = Ion.str, Ion.bytes, Ion.soaColumns

	local WORLD = Ion.vec3
	local VEL500 = Ion.vec3
	local DIR = Ion.vec3Q(1 / 511, true)
	local ROT = Ion.rot32
	local POSE = Ion.cframeQ(WORLD, ROT)
	local PART = U16

	local UNRELIABLE = { unreliable = true }

	local TEAM = Enum({ Red = true, Blue = true, Green = true, Yellow = true })
	local STANCE = Enum({ Standing = true, Crouching = true, Prone = true, Sliding = true, Airborne = true })
	local ITEM_KIND = Enum({
		Weapon = true,
		Armor = true,
		Consumable = true,
		Material = true,
		Quest = true,
		Cosmetic = true,
	})
	local RARITY = Enum({ Common = true, Uncommon = true, Rare = true, Epic = true, Legendary = true })
	local DAMAGE = Enum({ Physical = true, Fire = true, Ice = true, Lightning = true, Poison = true, True = true })
	local CHANNEL = Enum({ All = true, Team = true, Party = true, Whisper = true, System = true })
	local EMOTE = Enum({ Wave = true, Dance = true, Point = true, Cheer = true, Sit = true, Laugh = true })

	local VITALS = Struct({
		Health = Range(0, 1000),
		Shield = Range(0, 500),
		Stamina = Range(0, 100, 0.1),
	})
	local ITEM = Struct({
		Id = U16,
		Kind = ITEM_KIND,
		Rarity = RARITY,
		Count = Range(1, 999),
		Durability = Opt(Range(0, 1, 0.01)),
	})
	local SLOT = Struct({ Index = U8, Item = Opt(ITEM) })
	local UNIT = Struct({
		Id = U16,
		At = WORLD,
		Facing = DIR,
		Team = TEAM,
		Vitals = VITALS,
		Stance = STANCE,
	})
	local HIT = Struct({
		Target = U16,
		Amount = Range(0, 10000),
		Kind = DAMAGE,
		Critical = BOOL,
		At = WORLD,
	})
	local MODIFIER = Struct({
		Stat = U8,
		Amount = Range(-100, 100, 0.01),
		Seconds = Opt(Range(0, 600, 0.1)),
	})
	local PROJECTILE = Struct({
		Id = U32,
		Origin = WORLD,
		Velocity = VEL500,
		Kind = U8,
	})
	local SCORE = Struct({
		Player = U32,
		Kills = U16,
		Deaths = U16,
		Assists = U16,
		Points = I32,
		Team = TEAM,
	})
	local CELL = Struct({
		X = I16,
		Z = I16,
		Height = Range(-256, 256, 0.05),
		Material = U8,
	})
	local QUEST = Struct({
		Id = U16,
		Step = U8,
		Progress = List(U16, 8),
		Done = BOOL,
	})
	local PIECE = Struct({
		Kind = U16,
		At = Ion.vec3Q(0.25),
		Turn = ROT,
		Color = U8,
	})
	local MARKER = Struct({
		At = Ion.vec3Q(1),
		Kind = U8,
		Team = Opt(TEAM),
	})
	local MOMENT = Struct({
		Time = F64,
		Pose = POSE,
	})

	local ABILITY = Tagged({
		Dash = Struct({ Direction = DIR }),
		Blink = Struct({ To = WORLD }),
		Shield = Struct({ Seconds = Range(0, 10, 0.1) }),
		Heal = Struct({ Target = U16, Amount = U16 }),
		Summon = Struct({ Creature = U8, At = WORLD, Count = Range(1, 8) }),
	}, "Kind")
	local INTERACTION = Tagged({
		Door = Struct({ Id = U16, Open = BOOL }),
		Lever = Struct({ Id = U16, State = U8 }),
		Chest = Struct({ Id = U16 }),
		Talk = Struct({ Npc = U16, Line = U8 }),
	}, "Kind")
	local CHANGE = Tagged({
		Added = Struct({ Item = ITEM }),
		Removed = Struct({ Slot = U8 }),
		Moved = Struct({ From = U8, To = U8 }),
		Split = Struct({ Slot = U8, Count = U16 }),
	}, "Kind")

	local ToServer = Ion.toServer

	return {
		Move = ToServer(Ion.vec3Q(0.01, true), BOOL, U16, UNRELIABLE),
		Look = ToServer(Range(0, 360, 0.1), Range(-90, 90, 0.1), UNRELIABLE),
		Aim = ToServer(WORLD, DIR, BOOL, UNRELIABLE),
		Jump = ToServer(U16),
		Crouch = ToServer(BOOL),
		SetStance = ToServer(STANCE),
		Footstep = ToServer(Ion.vec3Q(0.1), U8, BOOL, UNRELIABLE),
		Interact = ToServer(INTERACTION),
		PlayEmote = ToServer(EMOTE),
		Ping = ToServer(F64, U32, UNRELIABLE),
		Teleport = ToServer(POSE),
		Camera = ToServer(POSE, F32, UNRELIABLE),

		Fire = ToServer(U16, WORLD, DIR, U32),
		HitReport = ToServer(List(HIT, 8)),
		Melee = ToServer(PART, Range(1, 5), BOOL),
		Reload = ToServer(U16, Range(0, 300)),
		SwitchWeapon = ToServer(Range(0, 9)),
		CastAbility = ToServer(ABILITY, U16),
		CancelAbility = ToServer(U16),
		Block = ToServer(BOOL, Opt(DIR)),
		Parry = ToServer(PART, Range(0, 1, 0.001)),
		Grenade = ToServer(WORLD, VEL500, Range(0, 10, 0.01), U8),
		Projectiles = ToServer(SoAColumns(PROJECTILE, { max = 32 })),
		Explosion = ToServer(WORLD, Range(0, 100, 0.1), List(HIT, 16)),
		Knockback = ToServer(PART, VEL500),
		Effects = ToServer(U16, List(MODIFIER, 8)),
		Revive = ToServer(PART),
		Downed = ToServer(Opt(U16), DAMAGE),
		Spectate = ToServer(Opt(U16)),
		Mark = ToServer(WORLD, U8, Opt(Str(24))),

		Equip = ToServer(U8),
		Unequip = ToServer(U8),
		MoveItem = ToServer(CHANGE),
		UseItem = ToServer(U8, Opt(U16)),
		DropItem = ToServer(U8, Range(1, 999), WORLD),
		PickUp = ToServer(List(Ion.varint, 16)),
		Craft = ToServer(U16, Range(1, 99), List(SLOT, 8)),
		Buy = ToServer(U16, U16, Range(1, 99)),
		Sell = ToServer(Map(U8, Range(1, 999), 32)),
		Trade = ToServer(U32, List(ITEM, 16), U32, BOOL),
		Inventory = ToServer(List(SLOT, 64)),
		Loadout = ToServer(Opt(ITEM), Opt(ITEM), List(ITEM, 4), Map(U8, ITEM, 6)),
		Wallet = ToServer(U32, U32, Map(Str(12), U32, 8)),
		Repair = ToServer(List(Range(0, 63), 16)),
		Salvage = ToServer(U8, List(BOOL, 8)),

		Chat = ToServer(CHANNEL, Str(200), Opt(U32)),
		Typing = ToServer(BOOL),
		PartyInvite = ToServer(U32),
		PartyAnswer = ToServer(U32, BOOL),
		Party = ToServer(List(U32, 8), U32, Opt(Str(32))),
		Friend = ToServer(U32, BOOL),
		ReportPlayer = ToServer(U32, U8, Opt(Str(500))),
		Voice = ToServer(Bytes(512), U16, UNRELIABLE),
		Gesture = ToServer(EMOTE, Opt(U16)),
		Nameplate = ToServer(Str(24), U32),
		Guild = ToServer(Str(32), Str(4), Map(U32, U8, 100)),
		Whisper = ToServer(U32, Str(200)),
		BlockPlayer = ToServer(U32, BOOL),

		Place = ToServer(U16, Ion.cframeQ(Ion.vec3Q(0.5), ROT)),
		RemovePieces = ToServer(List(U32, 32)),
		Paint = ToServer(U32, U32, U8),
		Terrain = ToServer(SoAColumns(CELL, { max = 64 })),
		Door = ToServer(PART, BOOL),
		Drive = ToServer(Range(-1, 1, 0.01), Range(-1, 1, 0.01), BOOL, BOOL, UNRELIABLE),
		Seat = ToServer(U16, Range(0, 7)),
		VehicleState = ToServer(POSE, VEL500, FixedList(Range(-1, 1, 0.01), 4), UNRELIABLE),
		Waypoints = ToServer(List(Ion.vec3Q(0.1), 16)),
		Scan = ToServer(WORLD, Range(0, 500, 0.5), List(U16, 32)),
		Harvest = ToServer(U32, U16, Range(0, 100)),
		Plant = ToServer(U16, WORLD, ROT),
		WeatherVote = ToServer(Range(0, 3)),
		Blueprint = ToServer(Str(32), List(PIECE, 128)),

		Snapshot = ToServer(SoAColumns(UNIT, { max = 64 }), U32),
		State = ToServer(WORLD, Ion.vec3Q(0.01), VITALS, STANCE, Opt(U16), List(MODIFIER, 8)),
		Scoreboard = ToServer(List(SCORE, 32), U16, Range(0, 3600, 0.1)),
		Quests = ToServer(List(QUEST, 10)),
		Settings = ToServer(F32, F32, F32, Range(50, 120, 1), BOOL, Map(Str(16), U16, 32)),
		Progress = ToServer(Map(U8, U16, 20), U32, List(Range(0, 200), 40)),
		MapChunk = ToServer(I16, I16, FixedList(Range(-256, 256, 0.05), 256), FixedList(U8, 256)),
		Leaderboard = ToServer(Map(U32, SCORE, 100)),
		Achievements = ToServer(List(Range(0, 4095), 64), Map(U16, Range(0, 1, 0.001), 32)),
		Minimap = ToServer(List(MARKER, 32)),
		Replay = ToServer(List(MOMENT, 16)),
		Telemetry = ToServer(Range(0, 240, 0.1), Range(0, 2000, 0.1), F32, Str(8), FixedList(BOOL, 16)),

		Heartbeat = ToServer(U32, F64),
		Ready = ToServer(BOOL, U16),
		Vote = ToServer(Range(0, 7)),
		KickPlayer = ToServer(U32, Opt(Str(100))),
		Command = ToServer(Str(24), List(Str(64), 8)),
		Purchase = ToServer(U32, Str(32)),
		Tutorial = ToServer(U8, BOOL),
		SavePreset = ToServer(Str(24), List(U16, 12)),
		BugReport = ToServer(Str(1000), Opt(Str(500)), U8),
		Analytics = ToServer(Str(32), Map(Str(16), F64, 16)),
		Cursor = ToServer(Range(0, 1, 0.0001), Range(0, 1, 0.0001), UNRELIABLE),
		Select = ToServer(List(U16, 64)),
		Order = ToServer(List(U16, 64), WORLD, U8),
		Formation = ToServer(Map(U16, Ion.vec3Q(0.1, true), 32)),
		Signal = ToServer(I32, I8),
		Clock = ToServer(F64, F32, U32),
	}
end

local function BuildLibrary(Ion: any, Label: string, NetName: string, Compiled: any?): Adapter.Library
	local PartIndex: { [Instance]: number } = {}

	local function IndexOf(Part: Instance): number
		if next(PartIndex) == nil then
			for Index, Each in Tests.Parts() do
				PartIndex[Each] = Index
			end
		end
		return assert(PartIndex[Part], `{Label}: the part is not in Tests.Parts`)
	end

	local Options = if Compiled ~= nil then { compiled = Compiled } else nil
	local Net = Ion.net(NetName, BuildSchema(Ion), Options)

	local Fire: { [string]: (Message: Tests.Message) -> () } = {}

	for _, Event in Tests.Events do
		local Channel = assert(Net[Event.Name], `{Label}: no channel for {Event.Name}`)
		local Send = Channel.send
		local Values = Adapter.Positions(Event)
		if PART_EVENTS[Event.Name] then
			local Count = #Event.Fields
			if Count == 1 then
				Fire[Event.Name] = function(Message: Tests.Message)
					Send(IndexOf(Message[1]))
				end
			elseif Count == 2 then
				Fire[Event.Name] = function(Message: Tests.Message)
					Send(IndexOf(Message[1]), Message[2])
				end
			else
				Fire[Event.Name] = function(Message: Tests.Message)
					Send(IndexOf(Message[1]), Message[2], Message[3])
				end
			end
		else
			Fire[Event.Name] = function(Message: Tests.Message)
				Send(Values(Message))
			end
		end
	end

	return {
		Form = { Columns = true },
		Fire = Fire,
		On = function(Event: string, Handler: (Player, ...any) -> ())
			local Channel = assert(Net[Event], `{Label}: no channel for {Event}`)
			if PART_EVENTS[Event] then
				Channel.on(function(Player: Player, Index: number, ...: any)
					Handler(Player, Tests.Parts()[Index], ...)
				end)
			else
				Channel.on(Handler)
			end
		end,
	}
end

return {
	BuildSchema = BuildSchema,
	BuildLibrary = BuildLibrary,
}
