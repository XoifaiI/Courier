--!strict

--[=[
	Serialize run: how long each code-generating library takes to write and to read one message, and
	how many bytes it sends for it, with no remotes and no network. Each library's real client and
	server modules are loaded together through FakeGame, so a timing covers the library's own Fire,
	the flush that builds its frame, and the receive loop that decodes it and calls the listener.
	Courier runs through its serializer output, which holds the writers and readers its API calls, so
	its timing leaves out the API's Fire and dispatch that the other libraries' timings include.

	Each test runs with frames of every size in MESSAGES_PER_FRAME, in payloads from the test's
	pool: small frames are what most games send, and large ones pass a library's size limits, such as
	the 64 KB of scratch Courier's reader keeps. Every library runs as shipped and
	interpreted, with its native marks removed, since servers and Android clients run native code
	and Windows clients interpret it; BlinkBlox ships with no native marks, so its two match.
	Before timing, each one must deliver exactly the payloads it was sent, the whole pool in frames
	of the case's size, and its bytes per message are the pool's average. Every read timing decodes
	the same frame, the pool's first payloads, and must deliver every message in it, so a library
	that drops or refuses messages is reported rather than timed as fast. A warm-up sizes each
	timing to about TARGET_SECONDS, then each round runs every variant in a shuffled order, and a
	time is the mean over Config.Serialize.Rounds rounds. The mean, not the best round, because a
	library that allocates pays for collections that fall in some timings and not others, and
	those are part of its cost. Courier runs twice in each mode; the gap between its two rows is
	the noise.

	The two timing loops carry @native, as servers and Android clients run native code, so they stay.
	Rows are sorted by the native write plus read time.

	Needs the copies serialize.sh writes into vendor/serialize. Set Config.Run to "Serialize" and
	press Play; it runs on the server alone and prints the results there.
--]=]

local Config = require("../Config")
local Harness = require("../Harness")
local Libraries = require("../Libraries")
local Tests = require("../Tests")
local FakeGame = require("@self/FakeGame")

local MESSAGES_PER_FRAME: { number } = { 8, 64 }
local TARGET_SECONDS = 0.06
local MAX_FRAMES = 10000
local STREAM_BYTES = 4 * 1024 * 1024

type Serializer = {
	Send: { [string]: (Value: any) -> () },
	Flush: () -> (),
	Receive: () -> (),
	FrameBytes: () -> number,
}

type Variant = {
	Row: string,
	Interpreted: boolean,
	Serializer: Serializer,
}

type Case = {
	Test: string,
	Messages: number,
}

type Result = {
	WriteSeconds: number,
	ReadSeconds: number,
	Rounds: number,
	Bytes: number?,
	WriteFrames: number,
	ReadFrames: number,
	Problem: string?,
}

local CONTROL_ROW = "Courier (again)"
local BEFORE_ROW = "Courier (before)"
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

local function FindCopies(Folder: string): Instance?
	local Bench = assert(assert(script.Parent, "Bench: Serialize has no parent").Parent, "Bench: Runs has no parent")
	local Vendor = Bench:FindFirstChild("Vendor")
	if Vendor == nil then
		return nil
	end
	local Serializers = Vendor:FindFirstChild("serialize")
	if Serializers == nil then
		return nil
	end
	return Serializers:FindFirstChild(Folder)
end

local function CopyIn(Folder: Instance, File: string): ModuleScript
	local Copy = Folder:FindFirstChild(File)
	assert(Copy and Copy:IsA("ModuleScript"), `missing from vendor/serialize: {Folder.Name}/{File}`)
	return Copy
end

local function CourierSerializer(Module: any, TestNames: { string }): Serializer
	local Stream = Module.NewStream(STREAM_BYTES)
	local Frame = buffer.create(0)
	local Send: { [string]: (Value: any) -> () } = {}
	for _, Test in TestNames do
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

local function GeneratedSerializer(
	Facts: Libraries.GeneratedFacts,
	Folder: Instance,
	Suffix: string,
	TestNames: { string }
): Serializer
	local World = FakeGame.New()
	local Server = FakeGame.Load(World, "Server", CopyIn(Folder, `Server{Suffix}`))
	local Client = FakeGame.Load(World, "Client", CopyIn(Folder, `Client{Suffix}`))

	local Send: { [string]: (Value: any) -> () } = {}
	for _, Test in TestNames do
		Send[Test] = Client[Test].Fire
		Server[Test][Facts.Listen](Deliver)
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

local function LoadVariants(TestNames: { string }): ({ Variant }, { string })
	local Variants: { Variant } = {}
	local Missing: { string } = {}

	for _, Name in Harness.Libraries() do
		if Name == "Courier" then
			local Folder = FindCopies("courier")
			if Folder == nil then
				table.insert(Missing, Name)
				continue
			end
			for _, Interpreted in { false, true } do
				local File = if Interpreted then "SerializerInterpreted" else "Serializer"
				local Serializer = CourierSerializer(require(CopyIn(Folder, File)) :: any, TestNames)
				table.insert(Variants, { Row = "Courier", Interpreted = Interpreted, Serializer = Serializer })
				table.insert(Variants, { Row = CONTROL_ROW, Interpreted = Interpreted, Serializer = Serializer })
			end
			local Before = FindCopies("courier-before")
			if Before ~= nil and Before:FindFirstChild("Serializer") ~= nil then
				for _, Interpreted in { false, true } do
					local File = if Interpreted then "SerializerInterpreted" else "Serializer"
					local Serializer = CourierSerializer(require(CopyIn(Before, File)) :: any, TestNames)
					table.insert(Variants, { Row = BEFORE_ROW, Interpreted = Interpreted, Serializer = Serializer })
				end
			end
			continue
		end

		local Facts = Libraries.Generated(Name)
		if Facts == nil then
			continue
		end
		local Folder = FindCopies(Facts.Folder)
		if Folder == nil then
			table.insert(Missing, Name)
			continue
		end
		for _, Interpreted in { false, true } do
			local Suffix = if Interpreted then "Interpreted" else ""
			local Ok, Serializer = pcall(GeneratedSerializer, Facts, Folder, Suffix, TestNames)
			if not Ok then
				table.insert(Missing, `{Name} (failed to load: {Serializer})`)
				break
			end
			table.insert(Variants, { Row = Name, Interpreted = Interpreted, Serializer = Serializer })
		end
	end
	return Variants, Missing
end

local function SendFrame(Serializer: Serializer, Send: (Value: any) -> (), Pool: { any }, First: number, Last: number)
	for Index = First, Last do
		Send(Pool[Index])
	end
	Serializer.Flush()
end

local function CheckFrame(Serializer: Serializer, Send: (Value: any) -> (), Pool: { any }, First: number, Last: number): string?
	table.clear(Delivery.Kept)
	Delivery.Count = 0
	Delivery.Keeping = true
	local Ok, Problem = pcall(function()
		SendFrame(Serializer, Send, Pool, First, Last)
		Serializer.Receive()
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

local function Check(Serializer: Serializer, Case: Case, Pool: { any }): (string?, number)
	local Send = Serializer.Send[Case.Test]
	local Bytes = 0
	for First = 1, #Pool, Case.Messages do
		local Problem = CheckFrame(Serializer, Send, Pool, First, math.min(First + Case.Messages - 1, #Pool))
		if Problem then
			return Problem, 0
		end
		Bytes += Serializer.FrameBytes()
	end
	return nil, Bytes / #Pool
end

local function SendReadFrame(Serializer: Serializer, Case: Case, Pool: { any })
	SendFrame(Serializer, Serializer.Send[Case.Test], Pool, 1, Case.Messages)
end

@native
local function TimeWrite(
	Serializer: Serializer,
	Send: (Value: any) -> (),
	Pool: { any },
	Messages: number,
	Frames: number
): number
	local Flush = Serializer.Flush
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
local function TimeRead(Serializer: Serializer, Frames: number): number
	local Receive = Serializer.Receive
	local Start = os.clock()
	for _ = 1, Frames do
		Receive()
	end
	return os.clock() - Start
end

local function FramesFor(SecondsPerFrame: number): number
	return math.clamp(math.ceil(TARGET_SECONDS / SecondsPerFrame), 1, MAX_FRAMES)
end

local function WarmUp(Serializer: Serializer, Case: Case, Pool: { any }, Result: Result): string?
	local Problem, Bytes = Check(Serializer, Case, Pool)
	if Problem then
		return Problem
	end
	Result.Bytes = Bytes
	local Send = Serializer.Send[Case.Test]
	Result.WriteFrames = FramesFor(TimeWrite(Serializer, Send, Pool, Case.Messages, 1))
	SendReadFrame(Serializer, Case, Pool)
	Result.ReadFrames = FramesFor(TimeRead(Serializer, 1))
	return nil
end

local function Measure(Serializer: Serializer, Case: Case, Pool: { any }, Result: Result): string?
	local Write = TimeWrite(Serializer, Serializer.Send[Case.Test], Pool, Case.Messages, Result.WriteFrames)

	SendReadFrame(Serializer, Case, Pool)
	Delivery.Count = 0
	local Read = TimeRead(Serializer, Result.ReadFrames)
	local Expected = Result.ReadFrames * Case.Messages
	if Delivery.Count ~= Expected then
		return `delivered {Delivery.Count} of {Expected} while timed`
	end

	Result.WriteSeconds += Write
	Result.ReadSeconds += Read
	Result.Rounds += 1
	return nil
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
		`{Config.Serialize.Rounds} rounds, times in µs per message, the mean of the rounds`,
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

		local function Total(Row: string): number?
			local Result = Native[Row]
			if Result == nil or Result.Rounds == 0 then
				return nil
			end
			return MeanWrite(Result, Case) + MeanRead(Result, Case)
		end
		table.sort(Rows, function(A: string, B: string): boolean
			local TotalA, TotalB = Total(A), Total(B)
			if TotalA == nil or TotalB == nil then
				return TotalA ~= nil and TotalB == nil
			end
			return TotalA < TotalB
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
				if Fast.Bytes then string.format("%.1f", Fast.Bytes) else "-",
				Microseconds(Fast, MeanWrite, Case),
				Microseconds(Fast, MeanRead, Case),
				Microseconds(Slow, MeanWrite, Case),
				Microseconds(Slow, MeanRead, Case)
			)
		end
		table.insert(Out, Rendered.Text())
	end
	Harness.Print("Serialize results", table.concat(Out, "\n\n"))
end

local function Server()
	local TestNames = Harness.Tests()
	local Variants, Missing = LoadVariants(TestNames)

	local Cases: { Case } = {}
	for _, Test in TestNames do
		for _, Messages in MESSAGES_PER_FRAME do
			table.insert(Cases, { Test = Test, Messages = Messages })
		end
	end

	local Results: { { Result } } = {}
	for CaseIndex, Case in Cases do
		local Pool = Tests.Pools[Case.Test]
		local Row: { Result } = {}
		Results[CaseIndex] = Row
		for Index, Variant in Variants do
			local Result: Result = {
				WriteSeconds = 0,
				ReadSeconds = 0,
				Rounds = 0,
				Bytes = nil,
				WriteFrames = 1,
				ReadFrames = 1,
				Problem = nil,
			}
			Row[Index] = Result
			local Ok, Problem = pcall(WarmUp, Variant.Serializer, Case, Pool, Result)
			Result.Problem = if Ok then Problem else `failed: {Problem}`
			task.wait()
		end
	end

	local Order: { number } = {}
	for Index in Variants do
		table.insert(Order, Index)
	end
	for Round = 1, Config.Serialize.Rounds do
		print(`Bench: serialize round {Round} of {Config.Serialize.Rounds}`)
		for CaseIndex, Case in Cases do
			local Pool = Tests.Pools[Case.Test]
			for _, Index in Harness.Shuffled(Order, Round * 1000 + CaseIndex) do
				local Result = Results[CaseIndex][Index]
				if Result.Problem then
					continue
				end
				local Ok, Problem = pcall(Measure, Variants[Index].Serializer, Case, Pool, Result)
				Result.Problem = if Ok then Problem else `failed: {Problem}`
				task.wait()
			end
		end
	end

	Report(Cases, Variants, Results, Missing)
end

return { Server = Server }
