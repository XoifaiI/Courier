--!nocheck
-- Checks FireAll, FireExcept and FireList against Fire. broadcast.rs writes the API module
-- beside this file as Implementation.luau, with Courier.luau standing in for the runtime.
--
-- For each number of players from 1 to 6, random messages go out through the three methods,
-- then the same messages go to each player one at a time through Fire, on fresh streams. Every
-- player's frames and instance lists must come out the same both ways, byte for byte: writing
-- once and appending, as the methods do past a few players, must not change what is sent.

local Mock = require("./Courier")
local Shims = require("./Shims")
local Api = require("./Implementation")
local Codec = Mock.Codec

local CAPACITY = 65536
local OPERATIONS = 120

math.randomseed(1)

local function Text(Most: number): string
	local Characters = table.create(math.random(0, Most))
	for Index = 1, #Characters do
		Characters[Index] = string.char(math.random(32, 126))
	end
	return table.concat(Characters)
end

-- A signalling NaN, little-endian: the bit pattern a copy through f64 words must keep.
local SIGNALLING_NAN = { 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF0, 0x7F }

-- Random bytes, or a run of signalling NaNs from a random phase, so some word of a short tail
-- copied in f64s holds one.
local function Bytes(Most: number): buffer
	local Data = buffer.create(math.random(0, Most))
	local Phase = math.random(0, 8)
	for Index = 0, buffer.len(Data) - 1 do
		local Byte = if Phase < 8 then SIGNALLING_NAN[(Index + Phase) % 8 + 1] else math.random(0, 255)
		buffer.writeu8(Data, Index, Byte)
	end
	return Data
end

-- One random message: the event and the values Fire takes after the player.
local MESSAGES = {
	function()
		return "Ping", { math.random(0, 65535) }
	end,
	function()
		return "Chat", { Text(64), math.random(0, 255) }
	end,
	function()
		local Values = table.create(math.random(0, 40))
		for Index = 1, #Values do
			Values[Index] = math.random(0, 65535)
		end
		local Names = table.create(math.random(0, 8))
		for Index = 1, #Names do
			Names[Index] = Text(10)
		end
		return "Items", { Values, Names }
	end,
	function()
		local Maybe = nil
		if math.random() < 0.5 then
			Maybe = { Data = table.create(math.random(0, 20)) }
			for Index = 1, #Maybe.Data do
				Maybe.Data[Index] = math.random(0, 255)
			end
		end
		local Rows = table.create(math.random(0, 10))
		for Index = 1, #Rows do
			Rows[Index] = math.random(0, 65535)
		end
		return "Nested", { Maybe, Rows }
	end,
	function()
		return "Moved", { math.random(0, 255), Text(16) }
	end,
	function()
		return "Spawned", { Shims.NewInstance("Folder"), Text(8) }
	end,
	function()
		return "Large", { Bytes(300) }
	end,
	function()
		return "Large", { Bytes(60) }
	end,
}

local function NewStreams()
	return { Codec.NewStream(CAPACITY), Codec.NewStream(CAPACITY) }
end

local function SetPlayers(Players: { any })
	table.clear(Mock.PlayerStreams)
	table.clear(Mock.PlayerList)
	table.clear(Mock.StreamList)
	for Index, Player in Players do
		local Streams = NewStreams()
		Mock.PlayerStreams[Player] = Streams
		Mock.PlayerList[Index] = Player
		Mock.StreamList[Index] = Streams
	end
end

-- Each player's two frames and instance lists, as text to compare.
local function Collect(Players: { any }): { string }
	local Out = {}
	for Index, Player in Players do
		local Parts = {}
		for Kind = 1, 2 do
			local Frame, Instances = Codec.Finish(Mock.PlayerStreams[Player][Kind])
			table.insert(Parts, buffer.tostring(Frame))
			for _, Instance in Instances or {} do
				table.insert(Parts, tostring(Instance))
			end
			table.insert(Parts, "|")
		end
		Out[Index] = table.concat(Parts, ",")
	end
	return Out
end

local Compared = 0
for Count = 1, 6 do
	local Players = {}
	for Index = 1, Count do
		Players[Index] = { Name = `Player{Index}` }
	end
	local Sent = {}
	for Index = 1, OPERATIONS do
		local Event, Values = MESSAGES[math.random(#MESSAGES)]()
		local Audience = math.random(1, 3)
		local Except = Players[math.random(Count)]
		local Recipients = {}
		for _, Player in Players do
			if math.random() < 0.6 then
				table.insert(Recipients, Player)
			end
		end
		Sent[Index] = { Event = Event, Values = Values, Audience = Audience, Except = Except, Recipients = Recipients }
	end

	SetPlayers(Players)
	for _, Message in Sent do
		local Methods = Api[Message.Event]
		if Message.Audience == 1 then
			Methods.FireAll(table.unpack(Message.Values))
		elseif Message.Audience == 2 then
			Methods.FireExcept(Message.Except, table.unpack(Message.Values))
		else
			Methods.FireList(Message.Recipients, table.unpack(Message.Values))
		end
	end
	local Broadcast = Collect(Players)

	SetPlayers(Players)
	for _, Message in Sent do
		for _, Player in Players do
			local Receives = Message.Audience == 1
				or (Message.Audience == 2 and Player ~= Message.Except)
				or (Message.Audience == 3 and table.find(Message.Recipients, Player) ~= nil)
			if Receives then
				Api[Message.Event].Fire(Player, table.unpack(Message.Values))
			end
		end
	end
	local OneByOne = Collect(Players)

	for Index = 1, Count do
		if Broadcast[Index] ~= OneByOne[Index] then
			error(`with {Count} players, player {Index} got other frames from FireAll, FireExcept and FireList than from Fire`)
		end
		Compared += 1
	end
end

print(`ok broadcast: {Compared} players' frames matched Fire, over {OPERATIONS} messages each`)
