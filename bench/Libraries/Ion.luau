--!strict

--[=[
	Ion: the 100 events of Tests through OpenLuau/Ion v0.2 (pure-Luau runtime), for the Benchmark
	and Attack runs. Uses Ion.soaColumns for @soa lists so Form has Columns set. Ion has no
	Instance codec, so the 5 events whose first field is a BasePart send the part's u16 index in
	Tests.Parts and resolve it back on the server, returning nil for an unknown index.

	Return type: the Ion Library
--]=]

local Adapter = require("./Adapter")
local IonSchema = require("./IonSchema")
local Tests = require("../Tests")

local Ion = require("../Vendor/ion") :: any

local PART_EVENTS: { [string]: boolean } = {
	Melee = true,
	Parry = true,
	Knockback = true,
	Revive = true,
	Door = true,
}

local PartIndex: { [Instance]: number } = {}

local function IndexOf(Part: Instance): number
	if next(PartIndex) == nil then
		for Index, Each in Tests.Parts() do
			PartIndex[Each] = Index
		end
	end
	return assert(PartIndex[Part], "Ion: the part is not in Tests.Parts")
end

local Net = Ion.net("Bench", IonSchema(Ion))

local Fire: { [string]: (Message: Tests.Message) -> () } = {}

for _, Event in Tests.Events do
	local Channel = assert(Net[Event.Name], `Ion: no channel for {Event.Name}`)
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

local Library: Adapter.Library = {
	Form = { Columns = true },
	Fire = Fire,
	On = function(Event: string, Handler: (Player, ...any) -> ())
		local Channel = assert(Net[Event], `Ion: no channel for {Event}`)
		if PART_EVENTS[Event] then
			Channel.on(function(Player: Player, Index: number, ...: any)
				Handler(Player, Tests.Parts()[Index], ...)
			end)
		else
			Channel.on(Handler)
		end
	end,
}

return Library
