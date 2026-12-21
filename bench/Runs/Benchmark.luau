--!strict

--[=[
	Benchmark run: Tests' 100 events, first through Courier's serializer alone on the server, then
	from the client to the server through every library. The order is Tests.Schedule, every event
	in turn, SCHEDULE_TURNS times, each event's messages taken from its pool in turn.

	The serializer part times the writers and readers Courier's API calls, with no remotes and no
	network, in frames of each size in MESSAGES_PER_FRAME. Reliable and unreliable events go in
	frames of their own, as they do on the wire. It runs as compiled and interpreted, with its
	native marks removed, since servers and Android clients run native code and Windows clients
	interpret it. Before timing, the whole schedule goes through in frames of the case's size and
	every message must come back as Tests.Same says; its bytes per message are the schedule's
	average, of the frames alone, as an instance goes in a list beside its frame. Every timing runs
	whole cycles of the schedule in frames of the case's size, so every event counts the same: a
	write timing writes and finishes them, a read timing decodes frames written once beforehand.
	Each check and each set of frames to read starts the writer's and the reader's @delta state
	afresh, as the two rows of a mode share one serializer. A warm-up sizes each timing to about
	TARGET_SECONDS, then each round runs every variant in a shuffled order, and a time is the mean
	over Config.Benchmark.SerializerRounds rounds. Courier runs twice in each mode; the gap between its two rows is the noise. The client
	waits for it.

	The live part fires every event Config.Benchmark.EachPerFrame times a frame for Seconds per
	library, Rounds times, libraries in a shuffled order each round, and reports how many frames a
	second the client keeps, what each message costs in bytes, bandwidth, client time and
	allocation, what was lost, and how much the server's heap rose. Allocation is counted over a
	whole frame, from one frame's fires to the next frame's, so a frame buffer a library builds when
	it sends is in it; a frame in which the collector ran gives no sample. The bytes are
	Harness.Size of the arguments every remote under ReplicatedStorage and Workspace delivered.
	Every library is loaded and connected before the first cell, so the background work of the
	others runs during each cell. The first CHECKED_PER_EVENT deliveries of each event from each
	library must match a message in the event's pool, as an unreliable one may be lost; a library
	that delivers one that does not is marked with the first event it got wrong. LEFT_OUT names the
	libraries this run cannot drive at this load.

	Needs what fetch.sh writes into vendor. Set Config.Run to "Benchmark" and press Play; the
	server prints the results.
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")
local Stats = game:GetService("Stats")

local Config = require("../Config")
local Harness = require("../Harness")
local Libraries = require("../Libraries")
local Tests = require("../Tests")

local SCHEDULE_TURNS = 16
local CHECKED_PER_EVENT = 16
local WINDOW = 0.25
local NORMAL_FRAMERATE = 60
local MESSAGES_PER_FRAME: { number } = { 8, 64 }
local TARGET_SECONDS = 0.06
local MAX_CYCLES = 1000
local STREAM_BYTES = 4 * 1024 * 1024
local CONTROL_ROW = "Courier (again)"
local SENDER = { Name = "BenchPlayer" }
local COLUMNS: Tests.Form = { Columns = true, DeepColumns = true }
local LEFT_OUT: { [string]: true } = {
	QuickNet = true, -- one unreliable call a frame with no size cap, past the 900 bytes Roblox takes
}

type Slot = { Event: Tests.Event, Message: Tests.Message }

type Frame = {
	Reliable: buffer,
	ReliableInstances: { any }?,
	Unreliable: buffer,
	UnreliableInstances: { any }?,
}

type Codec = {
	Writers: { (...any) -> () },
	Streams: { buffer },
	Values: { Tests.Message },
	Count: number,
	Reset: () -> (),
	Flush: (Into: Frame) -> (),
	Receive: (From: Frame) -> (),
}

type Variant = { Row: string, Interpreted: boolean, Codec: Codec }

type Timing = {
	WriteSeconds: number,
	ReadSeconds: number,
	Rounds: number,
	Bytes: number?,
	WriteCycles: number,
	ReadCycles: number,
	Problem: string?,
}

type Result = {
	Sent: number,
	Framerate: { number },
	Bandwidth: { number },
	Allocated: { number },
	FireMicroseconds: { number },
}

type Results = { [string]: Result }

local Delivery = {
	Count = 0,
	Keeping = false,
	Kept = {} :: { { Name: string, Values: Tests.Message } },
}

local function Benchmarked(): { string }
	local Names: { string } = {}
	for _, Name in Harness.Libraries() do
		if LEFT_OUT[Name] == nil then
			table.insert(Names, Name)
		end
	end
	return Names
end

local function Slots(Events: { Tests.Event }): { Slot }
	local Order = Tests.Schedule(Events, #Events * SCHEDULE_TURNS)
	local Taken: { [Tests.Event]: number } = {}
	local Out: { Slot } = {}
	for Index, Event in Order do
		local Pool = Tests.Pool(Event)
		local At = (Taken[Event] or 0) % #Pool + 1
		Taken[Event] = At
		Out[Index] = { Event = Event, Message = Pool[At] }
	end
	return Out
end

local function Shaped(Schedule: { Slot }, Form: Tests.Form): { Tests.Message }
	local Cache: { [Tests.Message]: Tests.Message } = {}
	local Out: { Tests.Message } = {}
	for Index, Slot in Schedule do
		local Message = Cache[Slot.Message]
		if Message == nil then
			Message = Tests.Shape(Slot.Event, Slot.Message, Form)
			Cache[Slot.Message] = Message
		end
		Out[Index] = Message
	end
	return Out
end

local function Percentile(Samples: { number }, Percent: number): number
	if #Samples == 0 then
		return 0
	end
	local Sorted = table.clone(Samples)
	table.sort(Sorted)
	return Sorted[math.clamp(math.ceil(#Sorted * Percent / 100), 1, #Sorted)]
end

local function Median(Samples: { number }): number
	return Percentile(Samples, 50)
end

local function Format(Samples: { number }, Pattern: string?): string
	if #Samples == 0 then
		return "-"
	end
	return string.format(Pattern or "%.0f", Median(Samples))
end

local function FormatSpread(Samples: { number }): string
	if #Samples == 0 then
		return "-"
	end
	return string.format("%.0f to %.0f", Percentile(Samples, 10), Percentile(Samples, 90))
end

local function Deliver(Name: string): (Sender: any, ...any) -> ()
	return function(_: any, ...: any)
		local Count = Delivery.Count + 1
		Delivery.Count = Count
		if Delivery.Keeping then
			Delivery.Kept[Count] = { Name = Name, Values = table.pack(...) :: any }
		end
	end
end

local function SerializerCopies(): Instance?
	local Vendor = ReplicatedStorage:WaitForChild("Bench"):FindFirstChild("Vendor")
	return if Vendor then Vendor:FindFirstChild("serializer") else nil
end

local function NewFrame(): Frame
	local Empty = buffer.create(0)
	return { Reliable = Empty, ReliableInstances = nil, Unreliable = Empty, UnreliableInstances = nil }
end

local function FrameBytes(Frame: Frame): number
	return buffer.len(Frame.Reliable) + buffer.len(Frame.Unreliable)
end

local function NewCodec(Module: any, Schedule: { Slot }): Codec
	local Reliable, Unreliable = Module.NewStream(STREAM_BYTES), Module.NewStream(STREAM_BYTES)
	local Writers: { (...any) -> () } = {}
	local Streams: { buffer } = {}
	for Index, Slot in Schedule do
		local Name = Slot.Event.Name
		Writers[Index] = assert(Module.Write[Name], `Bench: the serializer has no writer for {Name}`)
		Streams[Index] = if Slot.Event.Reliable then Reliable else Unreliable
		Module.ServerHandlers[Name] = Deliver(Name)
	end
	return {
		Writers = Writers,
		Streams = Streams,
		Values = Shaped(Schedule, COLUMNS),
		Count = #Schedule,
		Reset = function()
			Reliable, Unreliable = Module.NewStream(STREAM_BYTES), Module.NewStream(STREAM_BYTES)
			for Index, Slot in Schedule do
				Streams[Index] = if Slot.Event.Reliable then Reliable else Unreliable
			end
			Module.Forget(SENDER)
		end,
		Flush = function(Into: Frame)
			Into.Reliable, Into.ReliableInstances = Module.Finish(Reliable)
			Into.Unreliable, Into.UnreliableInstances = Module.Finish(Unreliable)
		end,
		Receive = function(From: Frame)
			Module.ReadReliableOnServer(From.Reliable, SENDER, From.ReliableInstances)
			Module.ReadUnreliableOnServer(From.Unreliable, SENDER, From.UnreliableInstances)
		end,
	}
end

local function LoadVariants(Schedule: { Slot }): { Variant }
	local Folder = SerializerCopies()
	local Variants: { Variant } = {}
	if Folder == nil then
		return Variants
	end
	for _, Interpreted in { false, true } do
		local Copy = Folder:FindFirstChild(if Interpreted then "SerializerInterpreted" else "Serializer")
		assert(Copy and Copy:IsA("ModuleScript"), "Bench: vendor/serializer is missing a copy; run fetch.sh")
		local Codec = NewCodec(require(Copy) :: any, Schedule)
		table.insert(Variants, { Row = "Courier", Interpreted = Interpreted, Codec = Codec })
		table.insert(Variants, { Row = CONTROL_ROW, Interpreted = Interpreted, Codec = Codec })
	end
	return Variants
end

local function WriteSlots(Codec: Codec, First: number, Last: number, Into: Frame)
	for Index = First, Last do
		local Value = Codec.Values[Index]
		Codec.Writers[Index](Codec.Streams[Index], table.unpack(Value, 1, Value.n))
	end
	Codec.Flush(Into)
end

local function CheckFrame(Codec: Codec, Schedule: { Slot }, First: number, Last: number, Into: Frame): string?
	table.clear(Delivery.Kept)
	Delivery.Count = 0
	Delivery.Keeping = true
	local Ok, Problem = pcall(function()
		WriteSlots(Codec, First, Last, Into)
		Codec.Receive(Into)
	end)
	Delivery.Keeping = false
	if not Ok then
		return `failed on messages {First} to {Last}: {Problem}`
	end
	local Expected: { Slot } = {}
	for _, Reliable in { true, false } do
		for Index = First, Last do
			if Schedule[Index].Event.Reliable == Reliable then
				table.insert(Expected, Schedule[Index])
			end
		end
	end
	if Delivery.Count ~= #Expected then
		return `delivered {Delivery.Count} of messages {First} to {Last}`
	end
	for Index, Slot in Expected do
		local Got = Delivery.Kept[Index]
		if Got.Name ~= Slot.Event.Name or not Tests.Same(Slot.Event, Slot.Message, Got.Values, COLUMNS) then
			return `{Slot.Event.Name} came back different`
		end
	end
	return nil
end

local function Check(Codec: Codec, Schedule: { Slot }, Messages: number): (string?, number)
	Codec.Reset()
	local Into = NewFrame()
	local Bytes = 0
	for First = 1, #Schedule, Messages do
		local Problem = CheckFrame(Codec, Schedule, First, math.min(First + Messages - 1, #Schedule), Into)
		if Problem then
			return Problem, 0
		end
		Bytes += FrameBytes(Into)
	end
	return nil, Bytes / #Schedule
end

local function WriteAll(Codec: Codec, Messages: number): { Frame }
	Codec.Reset()
	local Frames: { Frame } = {}
	for First = 1, Codec.Count, Messages do
		local Into = NewFrame()
		WriteSlots(Codec, First, math.min(First + Messages - 1, Codec.Count), Into)
		table.insert(Frames, Into)
	end
	return Frames
end

@native
local function TimeWrite(Codec: Codec, Messages: number, Cycles: number): number
	local Writers, Streams, Values, Count, Flush = Codec.Writers, Codec.Streams, Codec.Values, Codec.Count, Codec.Flush
	local Scratch = NewFrame()
	local Start = os.clock()
	for _ = 1, Cycles do
		for First = 1, Count, Messages do
			for Index = First, math.min(First + Messages - 1, Count) do
				local Value = Values[Index]
				Writers[Index](Streams[Index], table.unpack(Value, 1, Value.n))
			end
			Flush(Scratch)
		end
	end
	return os.clock() - Start
end

@native
local function TimeRead(Codec: Codec, Frames: { Frame }, Cycles: number): number
	local Receive = Codec.Receive
	local Start = os.clock()
	for _ = 1, Cycles do
		for _, Frame in Frames do
			Receive(Frame)
		end
	end
	return os.clock() - Start
end

local function CyclesFor(Seconds: number): number
	return math.clamp(math.ceil(TARGET_SECONDS / Seconds), 1, MAX_CYCLES)
end

local function WarmUp(Codec: Codec, Schedule: { Slot }, Messages: number, Timing: Timing): string?
	local Problem, Bytes = Check(Codec, Schedule, Messages)
	if Problem then
		return Problem
	end
	Timing.Bytes = Bytes
	Timing.WriteCycles = CyclesFor(TimeWrite(Codec, Messages, 1))
	Timing.ReadCycles = CyclesFor(TimeRead(Codec, WriteAll(Codec, Messages), 1))
	return nil
end

local function Measure(Codec: Codec, Messages: number, Timing: Timing): string?
	local Write = TimeWrite(Codec, Messages, Timing.WriteCycles)
	local Frames = WriteAll(Codec, Messages)
	Delivery.Count = 0
	local Read = TimeRead(Codec, Frames, Timing.ReadCycles)
	local Expected = Timing.ReadCycles * Codec.Count
	if Delivery.Count ~= Expected then
		return `delivered {Delivery.Count} of {Expected} while timed`
	end
	Timing.WriteSeconds += Write
	Timing.ReadSeconds += Read
	Timing.Rounds += 1
	return nil
end

local function Microseconds(Timing: Timing?, Write: boolean, Count: number): string
	if Timing == nil or Timing.Rounds == 0 then
		return "-"
	end
	local Cycles = if Write then Timing.WriteCycles else Timing.ReadCycles
	local Seconds = if Write then Timing.WriteSeconds else Timing.ReadSeconds
	return string.format("%.2f", Seconds / (Timing.Rounds * Cycles * Count) * 1e6)
end

local function ReportSerializer(Variants: { Variant }, Timings: { { Timing } }, Count: number)
	local Out: { string } = {
		`{Config.Benchmark.SerializerRounds} rounds, times in µs per message, the mean of the rounds`,
	}
	if #Variants == 0 then
		table.insert(Out, "Left out: Courier's serializer is not in vendor/serializer; run fetch.sh")
	end
	for CaseIndex, Messages in MESSAGES_PER_FRAME do
		local Rows = Harness.Table({
			`{Messages} a frame`,
			"Bytes per message",
			"Write",
			"Read",
			"Write interpreted",
			"Read interpreted",
		})
		local Native: { [string]: Timing } = {}
		local Interpreted: { [string]: Timing } = {}
		local Names: { string } = {}
		for Index, Variant in Variants do
			if not table.find(Names, Variant.Row) then
				table.insert(Names, Variant.Row)
			end
			local Into = if Variant.Interpreted then Interpreted else Native
			Into[Variant.Row] = Timings[CaseIndex][Index]
		end
		for _, Row in Names do
			local Fast, Slow = Native[Row], Interpreted[Row]
			local Problem = Fast.Problem or (Slow and Slow.Problem)
			Rows.Row(
				if Problem then `{Row} ({Problem})` else Row,
				if Fast.Bytes then string.format("%.1f", Fast.Bytes) else "-",
				Microseconds(Fast, true, Count),
				Microseconds(Fast, false, Count),
				Microseconds(Slow, true, Count),
				Microseconds(Slow, false, Count)
			)
		end
		table.insert(Out, Rows.Text())
	end
	Harness.Print("Benchmark: Courier's serializer, the mix of 100 events", table.concat(Out, "\n\n"))
end

local function TimeSerializer(Schedule: { Slot })
	local Variants = LoadVariants(Schedule)
	local Timings: { { Timing } } = {}
	for CaseIndex, Messages in MESSAGES_PER_FRAME do
		local Row: { Timing } = {}
		Timings[CaseIndex] = Row
		for Index, Variant in Variants do
			local Timing: Timing = {
				WriteSeconds = 0,
				ReadSeconds = 0,
				Rounds = 0,
				Bytes = nil,
				WriteCycles = 1,
				ReadCycles = 1,
				Problem = nil,
			}
			Row[Index] = Timing
			local Ok, Problem = pcall(WarmUp, Variant.Codec, Schedule, Messages, Timing)
			Timing.Problem = if Ok then Problem else `failed: {Problem}`
			task.wait()
		end
	end

	local Order: { number } = {}
	for Index in Variants do
		table.insert(Order, Index)
	end
	for Round = 1, Config.Benchmark.SerializerRounds do
		print(`Bench: serializer round {Round} of {Config.Benchmark.SerializerRounds}`)
		for CaseIndex, Messages in MESSAGES_PER_FRAME do
			for _, Index in Harness.Shuffled(Order, Round * 1000 + CaseIndex) do
				local Timing = Timings[CaseIndex][Index]
				if Timing.Problem == nil then
					local Ok, Problem = pcall(Measure, Variants[Index].Codec, Messages, Timing)
					Timing.Problem = if Ok then Problem else `failed: {Problem}`
				end
				task.wait()
			end
		end
	end
	ReportSerializer(Variants, Timings, #Schedule)
end

local function Windows(Length: number): (DeltaTime: number) -> (boolean, boolean, number)
	local Total, Count = 0, 0
	return function(DeltaTime: number): (boolean, boolean, number)
		Total += DeltaTime
		if Total < Length then
			return false, false, 0
		end
		local Window = Total
		Total = 0
		Count += 1
		return true, Count > 1, Window
	end
end

local function ArgumentsSize(...: any): number
	local Total = 0
	for Index = 1, select("#", ...) do
		Total += Harness.Size((select(Index, ...)))
	end
	return Total
end

local function MatchesPool(Event: Tests.Event, Delivered: Tests.Message, Form: Tests.Form): boolean
	for _, Message in Tests.Pool(Event) do
		if Tests.Same(Event, Message, Delivered, Form) then
			return true
		end
	end
	return false
end

local function FiresPerFrame(): number
	return Config.Benchmark.EachPerFrame * #Harness.Events()
end

local function Fire(Library: Libraries.Library, Schedule: { Slot }, Values: { Tests.Message }, Result: Result)
	local Fires = FiresPerFrame()
	local Senders: { (Message: Tests.Message) -> () } = {}
	for Index, Slot in Schedule do
		Senders[Index] = Library.Fire[Slot.Event.Name]
	end
	local Count = #Schedule
	local Next = 0
	local Tick = Windows(WINDOW)
	local Frames = 0
	local CycleStart: number? = nil
	local Connection = RunService.PostSimulation:Connect(function(DeltaTime: number)
		local Now = gcinfo()
		if CycleStart and Now >= CycleStart then
			table.insert(Result.Allocated, (Now - CycleStart) * 1024 / Fires)
		end
		CycleStart = Now
		Frames += 1
		local Ended, Kept, Window = Tick(DeltaTime)
		if Ended then
			if Kept then
				local Framerate = Frames / Window
				table.insert(Result.Framerate, Framerate)
				table.insert(Result.Bandwidth, Stats.DataSendKbps * NORMAL_FRAMERATE / Framerate)
			end
			Frames = 0
		end
		local Start = os.clock()
		for _ = 1, Fires do
			Next = Next % Count + 1
			Senders[Next](Values[Next])
		end
		table.insert(Result.FireMicroseconds, (os.clock() - Start) * 1e6 / Fires)
		Result.Sent += Fires
	end)
	task.wait(Config.Benchmark.Seconds)
	Connection:Disconnect()
end

local function Server()
	local Bench = ReplicatedStorage:WaitForChild("Bench")
	local Events = Harness.Events()
	local Received: { [string]: number } = {}
	local Counted: { [string]: number } = {}
	local Bytes: { [string]: number } = {}
	local Rise: { [string]: number } = {}
	local Wrong: { [string]: string } = {}
	local Running: string? = nil
	local CellStart, CellPeak = 0, 0
	local SerializerDone = false

	for _, Name in Benchmarked() do
		local Library = Libraries.Load(Name)
		local Checked: { [Tests.Event]: number } = {}
		Received[Name] = 0
		Counted[Name] = 0
		Bytes[Name] = 0
		for _, Event in Events do
			Checked[Event] = 0
			Library.On(Event.Name, function(_: Player, ...: any)
				Received[Name] += 1
				if Running ~= Name then
					return
				end
				Counted[Name] += 1
				local Done = Checked[Event]
				if Done < CHECKED_PER_EVENT then
					Checked[Event] = Done + 1
					if Wrong[Name] == nil and not MatchesPool(Event, table.pack(...) :: any, Library.Form) then
						Wrong[Name] = Event.Name
					end
				end
			end)
		end
	end

	local function Watch(Item: Instance)
		if Item.Parent == Bench then
			return
		end
		if Item:IsA("RemoteEvent") or Item:IsA("UnreliableRemoteEvent") then
			Item.OnServerEvent:Connect(function(_: Player, ...: any)
				local Name = Running
				if Name then
					Bytes[Name] += ArgumentsSize(...)
				end
			end)
		end
	end
	for _, Root in Harness.Roots() do
		for _, Item in Root:GetDescendants() do
			Watch(Item)
		end
		Root.DescendantAdded:Connect(Watch)
	end

	Harness.Listen("Running", function(_: Player, Name: string?)
		local Previous = Running
		if Previous then
			Rise[Previous] = math.max(Rise[Previous] or 0, CellPeak - CellStart)
		end
		Running = Name
		CellStart = gcinfo()
		CellPeak = CellStart
	end)

	RunService.Heartbeat:Connect(function()
		if Running then
			CellPeak = math.max(CellPeak, gcinfo())
		end
	end)

	Harness.Handle("Start", function(): boolean
		while not SerializerDone do
			task.wait()
		end
		return true
	end)

	Harness.Handle("Report", function(_: Player, Results: Results, ClientMemory: { [string]: number }): boolean
		local Rows = Harness.Table({
			`{#Events} events, each {Config.Benchmark.EachPerFrame} times a frame: {FiresPerFrame()} messages`,
			"FPS",
			"FPS P10 to P90",
			"Bytes per message",
			"KB/s at 60 FPS",
			"Lost",
			"Client µs per message",
			"Client bytes allocated per message",
			"Server heap rise MB",
		})
		local Ranked = Benchmarked()
		table.sort(Ranked, function(A: string, B: string): boolean
			return Median(Results[A].Framerate) > Median(Results[B].Framerate)
		end)
		for _, Name in Ranked do
			local Result = Results[Name]
			Rows.Row(
				if Wrong[Name] then `{Name} (wrong data: {Wrong[Name]})` else Name,
				Format(Result.Framerate),
				FormatSpread(Result.Framerate),
				string.format("%.1f", Bytes[Name] / math.max(Counted[Name], 1)),
				Format(Result.Bandwidth),
				string.format("%.1f%%", (1 - Received[Name] / math.max(Result.Sent, 1)) * 100),
				Format(Result.FireMicroseconds, "%.2f"),
				Format(Result.Allocated),
				string.format("%.1f", (Rise[Name] or 0) / 1024)
			)
		end

		local ServerMemory = Harness.Memory()
		local ByMemory = Benchmarked()
		table.sort(ByMemory, function(A: string, B: string): boolean
			return ServerMemory[A] + ClientMemory[A] < ServerMemory[B] + ClientMemory[B]
		end)
		local Memory = Harness.Table({ "Memory held after the run", "Server KB", "Client KB" })
		for _, Name in ByMemory do
			Memory.Row(
				Name,
				string.format("%.0f", ServerMemory[Name] / 1024),
				string.format("%.0f", ClientMemory[Name] / 1024)
			)
		end
		Harness.Print("Benchmark: every library, the mix of 100 events", `{Rows.Text()}\n\n{Memory.Text()}`)
		return true
	end)

	TimeSerializer(Slots(Events))
	SerializerDone = true
end

local function Client()
	local Schedule = Slots(Harness.Events())
	local Loaded: { [string]: Libraries.Library } = {}
	local Values: { [string]: { Tests.Message } } = {}
	local Results: Results = {}
	for _, Name in Benchmarked() do
		local Library = Libraries.Load(Name)
		Loaded[Name] = Library
		Values[Name] = Shaped(Schedule, Library.Form)
		Results[Name] = { Sent = 0, Framerate = {}, Bandwidth = {}, Allocated = {}, FireMicroseconds = {} }
	end

	Harness.Call("Start")
	for Round = 1, Config.Benchmark.Rounds do
		for _, Name in Harness.Shuffled(Benchmarked(), Round) do
			print(`Bench: round {Round}, {Name}`)
			Harness.Notify("Running", Name)
			Fire(Loaded[Name], Schedule, Values[Name], Results[Name])
			Harness.Drain()
			Harness.Notify("Running", nil)
		end
	end
	Harness.Call("Report", Results, Harness.Memory())
end

return { Server = Server, Client = Client }
