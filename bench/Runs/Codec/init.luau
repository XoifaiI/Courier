--!strict

--[=[
	Codec run: how long each code-generating library takes to write and to read one message, and
	how many bytes it sends for it, with no remotes and no network. Each library's real client and
	server modules are loaded together through FakeGame, so a timing covers the library's own Fire,
	the flush that builds its frame, and the receive loop that decodes it and calls the listener.
	Courier runs through its codec output, which holds the writers and readers its API calls, so
	its timing leaves out the API's Fire and dispatch that the other libraries' timings include.

	Each test runs with frames of every size in FRAME_SIZES, in payloads from the test's pool:
	small frames are what most games send, and large ones pass a library's size limits, such as
	the 64 KB of scratch Courier's reader keeps. Every library runs as shipped and
	interpreted, with its native marks removed, since servers and Android clients run native code
	and Windows clients interpret it; BlinkBlox ships with no native marks, so its two match.
	Before timing, each one must deliver exactly the payloads it was sent, the whole pool in frames
	of the case's size, and its bytes per message are the pool's average. Every read timing decodes
	the same frame, the pool's first payloads, and must deliver every message in it, so a library
	that drops or refuses messages is reported rather than timed as fast. A warm-up sizes each
	timing to about TARGET_SECONDS, then each round runs every variant in a shuffled order, and a
	time is the mean over Config.Codec.Rounds rounds. The mean, not the best round, because a
	library that allocates pays for collections that fall in some timings and not others, and
	those are part of its cost. Courier runs twice in each mode; the gap between its two rows is
	the noise.

	Needs the copies codec.sh writes into vendor/codec. Set Config.Run to "Codec" and press Play;
	it runs on the server alone and prints the results there.
--]=]

local FakeGame = require("@self/FakeGame")
local Harness = require("../Harness")

local FRAME_SIZES: { number } = { 8, 64 }
local TARGET_SECONDS = 0.06
local MOST_FRAMES = 10000
local STREAM_BYTES = 4 * 1024 * 1024

type Codec = {
	Send: { [string]: (Value: any) -> () },
	Flush: () -> (),
	Receive: () -> (),
	FrameBytes: () -> number,
}

type Variant = {
	Row: string,
	Interpreted: boolean,
	Codec: Codec,
}

type Case = {
	Test: string,
	Messages: number,
}

type Result = {
	WriteSeconds: number,
	ReadSeconds: number,
	Rounds: number,
	Bytes: number,
	WriteFrames: number,
	ReadFrames: number,
	Problem: string?,
}

type Generated = {
	Name: string,
	Folder: string,
	Listen: "On" | "SetCallback",
}

local GENERATED: { Generated } = {
	{ Name = "Blink", Folder = "blink", Listen = "On" },
	{ Name = "BlinkBlox", Folder = "blinkblox", Listen = "On" },
	{ Name = "NetRayCompile", Folder = "netraycompile", Listen = "On" },
	{ Name = "Zap", Folder = "zap", Listen = "SetCallback" },
}

local CONTROL_ROW = "Courier (again)"
local SENDER = { Name = "BenchPlayer" }

local Delivery = {
	Count = 0,
	Keeping = false,
	Kept = {} :: { any },
}

local function Deliver(_: any, Value: any)
	local Count = Delivery.Count + 1
	Delivery.Count = Count
	if Delivery.Keeping then
		Delivery.Kept[Count] = Value
	end
end

local function Copies(Folder: string): Instance?
	local Bench = (script.Parent :: Instance).Parent :: Instance
	local Vendor = Bench:FindFirstChild("Vendor")
	if Vendor == nil then
		return nil
	end
	local Codecs = Vendor:FindFirstChild("codec")
	if Codecs == nil then
		return nil
	end
	return Codecs:FindFirstChild(Folder)
end

local function Wanted(Name: string): boolean
	local Only = Harness.Config.Libraries
	return Only == nil or table.find(Only, Name) ~= nil
end

local function CourierCodec(Module: any, Tests: { string }): Codec
	local Stream = Module.NewStream(STREAM_BYTES)
	local Frame = buffer.create(0)
	local Send: { [string]: (Value: any) -> () } = {}
	for _, Test in Tests do
		local Write = Module.Write[Test]
		Send[Test] = function(Value: any)
			Write(Stream, Value)
		end
		Module.ServerHandlers[Test] = Deliver
	end
	return {
		Send = Send,
		Flush = function()
			Frame = Module.Finish(Stream)
		end,
		Receive = function()
			Module.ReadReliableOnServer(Frame, SENDER)
		end,
		FrameBytes = function(): number
			return buffer.len(Frame)
		end,
	}
end

local function GeneratedCodec(Library: Generated, Folder: Instance, Suffix: string, Tests: { string }): Codec
	local World = FakeGame.New()
	FakeGame.Enter(World, "Server")
	local Server = require(Folder:FindFirstChild(`Server{Suffix}`) :: ModuleScript) :: any
	FakeGame.Enter(World, "Client")
	local Client = require(Folder:FindFirstChild(`Client{Suffix}`) :: ModuleScript) :: any
	FakeGame.Leave()

	local Send: { [string]: (Value: any) -> () } = {}
	for _, Test in Tests do
		Send[Test] = Client[Test].Fire
		Server[Test][Library.Listen](Deliver)
	end
	return {
		Send = Send,
		Flush = function()
			FakeGame.Flush(World)
		end,
		Receive = function()
			FakeGame.Receive(World)
		end,
		FrameBytes = function(): number
			return FakeGame.FrameBytes(World)
		end,
	}
end

local function LoadVariants(Tests: { string }): ({ Variant }, { string })
	local Variants: { Variant } = {}
	local Missing: { string } = {}

	local CourierCopies = Copies("courier")
	if Wanted("Courier") and CourierCopies then
		for _, Interpreted in { false, true } do
			local File = if Interpreted then "CodecInterpreted" else "Codec"
			local Module = require(CourierCopies:FindFirstChild(File) :: ModuleScript) :: any
			local Codec = CourierCodec(Module, Tests)
			table.insert(Variants, { Row = "Courier", Interpreted = Interpreted, Codec = Codec })
			table.insert(Variants, { Row = CONTROL_ROW, Interpreted = Interpreted, Codec = Codec })
		end
	elseif Wanted("Courier") then
		table.insert(Missing, "Courier")
	end

	for _, Library in GENERATED do
		if not Wanted(Library.Name) then
			continue
		end
		local Folder = Copies(Library.Folder)
		if Folder == nil then
			table.insert(Missing, Library.Name)
			continue
		end
		for _, Interpreted in { false, true } do
			local Suffix = if Interpreted then "Interpreted" else ""
			local Ok, Codec = pcall(GeneratedCodec, Library, Folder, Suffix, Tests)
			FakeGame.Leave()
			if not Ok then
				table.insert(Missing, `{Library.Name} (failed to load: {Codec})`)
				break
			end
			table.insert(Variants, { Row = Library.Name, Interpreted = Interpreted, Codec = Codec })
		end
	end
	return Variants, Missing
end

local function SendFrame(Codec: Codec, Send: (Value: any) -> (), Pool: { any }, First: number, Last: number)
	for Index = First, Last do
		Send(Pool[Index])
	end
	Codec.Flush()
end

local function CheckFrame(Codec: Codec, Send: (Value: any) -> (), Pool: { any }, First: number, Last: number): string?
	table.clear(Delivery.Kept)
	Delivery.Count = 0
	Delivery.Keeping = true
	local Ok, Problem = pcall(function()
		SendFrame(Codec, Send, Pool, First, Last)
		Codec.Receive()
	end)
	Delivery.Keeping = false
	if not Ok then
		return `failed on payloads {First} to {Last}: {Problem}`
	end

	local Sent = Last - First + 1
	if Delivery.Count ~= Sent then
		return `delivered {Delivery.Count} of payloads {First} to {Last}`
	end
	for Offset = 1, Sent do
		if not Harness.Same(Pool[First + Offset - 1], Delivery.Kept[Offset]) then
			return `payload {First + Offset - 1} came back different`
		end
	end
	return nil
end

local function Check(Codec: Codec, Case: Case, Pool: { any }): (string?, number)
	local Send = Codec.Send[Case.Test]
	local Bytes = 0
	for First = 1, #Pool, Case.Messages do
		local Problem = CheckFrame(Codec, Send, Pool, First, math.min(First + Case.Messages - 1, #Pool))
		if Problem then
			return Problem, 0
		end
		Bytes += Codec.FrameBytes()
	end
	return nil, Bytes / #Pool
end

local function SendReadFrame(Codec: Codec, Case: Case, Pool: { any })
	SendFrame(Codec, Codec.Send[Case.Test], Pool, 1, Case.Messages)
end

@native
local function TimeWrite(Codec: Codec, Send: (Value: any) -> (), Pool: { any }, Messages: number, Frames: number): number
	local Flush = Codec.Flush
	local PoolSize = #Pool
	local Next = 0
	local Start = os.clock()
	for _ = 1, Frames do
		for _ = 1, Messages do
			Next += 1
			if Next > PoolSize then
				Next = 1
			end
			Send(Pool[Next])
		end
		Flush()
	end
	return os.clock() - Start
end

@native
local function TimeRead(Codec: Codec, Frames: number): number
	local Receive = Codec.Receive
	local Start = os.clock()
	for _ = 1, Frames do
		Receive()
	end
	return os.clock() - Start
end

local function FramesFor(SecondsPerFrame: number): number
	return math.clamp(math.ceil(TARGET_SECONDS / SecondsPerFrame), 1, MOST_FRAMES)
end

local function WarmUp(Codec: Codec, Case: Case, Pool: { any }, Result: Result)
	local Problem, Bytes = Check(Codec, Case, Pool)
	if Problem then
		Result.Problem = Problem
		return
	end
	Result.Bytes = Bytes
	local Send = Codec.Send[Case.Test]
	Result.WriteFrames = FramesFor(TimeWrite(Codec, Send, Pool, Case.Messages, 1))
	SendReadFrame(Codec, Case, Pool)
	Result.ReadFrames = FramesFor(TimeRead(Codec, 1))
end

local function Measure(Codec: Codec, Case: Case, Pool: { any }, Result: Result)
	local Write = TimeWrite(Codec, Codec.Send[Case.Test], Pool, Case.Messages, Result.WriteFrames)

	SendReadFrame(Codec, Case, Pool)
	Delivery.Count = 0
	local Read = TimeRead(Codec, Result.ReadFrames)
	local Expected = Result.ReadFrames * Case.Messages
	if Delivery.Count ~= Expected then
		Result.Problem = `delivered {Delivery.Count} of {Expected} while timed`
		return
	end

	Result.WriteSeconds += Write
	Result.ReadSeconds += Read
	Result.Rounds += 1
end

local function MeanWrite(Result: Result, Case: Case): number
	return Result.WriteSeconds / (Result.Rounds * Result.WriteFrames * Case.Messages)
end

local function MeanRead(Result: Result, Case: Case): number
	return Result.ReadSeconds / (Result.Rounds * Result.ReadFrames * Case.Messages)
end

local function Microseconds(Result: Result?, Mean: (Result, Case) -> number, Case: Case): string
	if Result == nil or Result.Rounds == 0 then
		return "-"
	end
	return string.format("%.2f", Mean(Result, Case) * 1e6)
end

local function Report(Cases: { Case }, Variants: { Variant }, Results: { { Result } }, Missing: { string })
	local Out: { string } = {
		`{Harness.Config.Codec.Rounds} rounds, times in µs per message, the mean of the rounds`,
	}
	if #Missing > 0 then
		table.insert(Out, `Left out: {table.concat(Missing, ", ")}`)
	end

	for CaseIndex, Case in Cases do
		local Rows: { string } = {}
		local Native: { [string]: Result } = {}
		local Interpreted: { [string]: Result } = {}
		for Index, Variant in Variants do
			if not table.find(Rows, Variant.Row) then
				table.insert(Rows, Variant.Row)
			end
			if Variant.Interpreted then
				Interpreted[Variant.Row] = Results[CaseIndex][Index]
			else
				Native[Variant.Row] = Results[CaseIndex][Index]
			end
		end

		local function Total(Row: string): number
			local Result = Native[Row]
			if Result == nil or Result.Rounds == 0 then
				return math.huge
			end
			return MeanWrite(Result, Case) + MeanRead(Result, Case)
		end
		table.sort(Rows, function(A: string, B: string): boolean
			return Total(A) < Total(B)
		end)

		local Rendered = Harness.Table({
			`{Case.Test}, {Case.Messages} a frame`,
			"Bytes per message",
			"Write",
			"Read",
			"Write interpreted",
			"Read interpreted",
		})
		for _, Row in Rows do
			local Fast = Native[Row]
			local Slow = Interpreted[Row]
			local Problem = Fast.Problem or (Slow and Slow.Problem)
			local Label = if Problem then `{Row} ({Problem})` else Row
			Rendered.Row(
				Label,
				string.format("%.1f", Fast.Bytes),
				Microseconds(Fast, MeanWrite, Case),
				Microseconds(Fast, MeanRead, Case),
				Microseconds(Slow, MeanWrite, Case),
				Microseconds(Slow, MeanRead, Case)
			)
		end
		table.insert(Out, Rendered.Text())
	end
	Harness.Print("Codec results", table.concat(Out, "\n\n"))
end

local function Server()
	local Tests = Harness.Tests()
	local Variants, Missing = LoadVariants(Tests)

	local Cases: { Case } = {}
	for _, Test in Tests do
		for _, Messages in FRAME_SIZES do
			table.insert(Cases, { Test = Test, Messages = Messages })
		end
	end

	local Results: { { Result } } = {}
	for CaseIndex, Case in Cases do
		local Pool = Harness.Pool(Case.Test)
		local Row: { Result } = {}
		Results[CaseIndex] = Row
		for Index, Variant in Variants do
			local Result: Result =
				{ WriteSeconds = 0, ReadSeconds = 0, Rounds = 0, Bytes = 0, WriteFrames = 1, ReadFrames = 1, Problem = nil }
			Row[Index] = Result
			local Ok, Problem = pcall(WarmUp, Variant.Codec, Case, Pool, Result)
			if not Ok then
				Result.Problem = `failed: {Problem}`
			end
			task.wait()
		end
	end

	local Order: { number } = {}
	for Index in Variants do
		table.insert(Order, Index)
	end
	for Round = 1, Harness.Config.Codec.Rounds do
		print(`Bench: codec round {Round} of {Harness.Config.Codec.Rounds}`)
		for CaseIndex, Case in Cases do
			local Pool = Harness.Pool(Case.Test)
			for _, Index in Harness.Shuffled(Order, Round * 1000 + CaseIndex) do
				local Result = Results[CaseIndex][Index]
				if Result.Problem then
					continue
				end
				local Ok, Problem = pcall(Measure, Variants[Index].Codec, Case, Pool, Result)
				if not Ok then
					Result.Problem = `failed: {Problem}`
				end
				task.wait()
			end
		end
	end

	Report(Cases, Variants, Results, Missing)
end

local function Client() end

return { Server = Server, Client = Client }
