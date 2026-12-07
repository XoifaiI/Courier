--!strict

--[=[
	Throughput run: how many frames a second each library keeps while the client fires
	Config.Throughput.FiresPerFrame payloads a frame at the server, with what each message costs in
	bytes, bandwidth and client allocation, and how much the server's heap rises. Allocation is
	counted over a whole frame, from one frame's fires to the next frame's, so the frame buffer a
	library builds when it sends is in it. A frame in which the collector ran gives no allocation
	sample, and a column with no samples shows "-".
	The bytes are Harness.Size of the delivered values, counted on every remote event under
	ReplicatedStorage and Workspace, so they are exact only for libraries that send buffers.
	Every library is loaded and connected before the first cell, so the background work of the
	others runs during each cell. Libraries take turns in a shuffled order each round, and the first
	payload each delivers is compared with the one sent. Measures the whole path, remotes and network included, so it is
	noisier than the Serialize run. Set Config.Run to "Throughput" and press Play; the server prints
	the results.
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")
local Stats = game:GetService("Stats")

local Config = require("../Config")
local Harness = require("../Harness")
local Libraries = require("../Libraries")
local Tests = require("../Tests")

local WINDOW = 0.25
local NORMAL_FRAMERATE = 60

type Result = {
	Sent: number,
	Framerate: { number },
	Bandwidth: { number },
	Allocated: { number },
}

type Results = { [string]: { [string]: Result } }

local function CellKey(Test: string, Name: string): string
	return `{Test}/{Name}`
end

local function ArgumentsSize(...: any): number
	local Total = 0
	for Index = 1, select("#", ...) do
		Total += Harness.Size((select(Index, ...)))
	end
	return Total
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

local function Format(Samples: { number }): string
	if #Samples == 0 then
		return "-"
	end
	return string.format("%.0f", Median(Samples))
end

local function FormatSpread(Samples: { number }): string
	if #Samples == 0 then
		return "-"
	end
	local Low = string.format("%.0f", Percentile(Samples, 10))
	local High = string.format("%.0f", Percentile(Samples, 90))
	return `{Low} to {High}`
end

local function Measure(Fire: (any) -> (), Pool: { any }, Result: Result)
	local Fires = Config.Throughput.FiresPerFrame
	local Count = #Pool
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
		for _ = 1, Fires do
			Next = Next % Count + 1
			Fire(Pool[Next])
		end
		Result.Sent += Fires
	end)
	task.wait(Config.Throughput.Seconds)
	Connection:Disconnect()
end

local function Server()
	local Bench = ReplicatedStorage:WaitForChild("Bench")
	local Received: { [string]: number } = {}
	local Counted: { [string]: number } = {}
	local Bytes: { [string]: number } = {}
	local Rise: { [string]: number } = {}
	local CellStart, CellPeak = 0, 0
	local Wrong: { [string]: boolean } = {}
	local Running: string? = nil
	local First = false

	for _, Name in Harness.Libraries() do
		local Library = Libraries.Load(Name)
		for _, Test in Harness.Tests() do
			if not table.find(Library.Tests, Test) then
				continue
			end
			local Key = CellKey(Test, Name)
			local Expected = Tests.Pools[Test][1]
			Received[Key] = 0
			Counted[Key] = 0
			Bytes[Key] = 0
			Library.On(Test, function(_: Player, Value: any)
				Received[Key] += 1
				if Running ~= Key then
					return
				end
				Counted[Key] += 1
				if First then
					First = false
					if not Harness.Same(Expected, Value) then
						Wrong[Key] = true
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
				local Key = Running
				if Key and Bytes[Key] then
					Bytes[Key] += ArgumentsSize(...)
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

	Harness.Listen("Running", function(_: Player, Key: string?)
		local Previous = Running
		if Previous then
			Rise[Previous] = math.max(Rise[Previous] or 0, CellPeak - CellStart)
		end
		Running = Key
		First = Key ~= nil
		CellStart = gcinfo()
		CellPeak = CellStart
	end)

	RunService.Heartbeat:Connect(function()
		if Running then
			CellPeak = math.max(CellPeak, gcinfo())
		end
	end)

	Harness.Handle("Report", function(_: Player, Results: Results, ClientMemory: { [string]: number }): boolean
		local Out: { string } = {}
		local ServerMemory = Harness.Memory()
		local ByMemory = Harness.Libraries()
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
		for _, Test in Harness.Tests() do
			local Rows = Harness.Table({
				Test,
				"FPS",
				"FPS P10 to P90",
				"Bytes per message",
				"KB/s at 60 FPS",
				"Lost",
				"Client bytes allocated per message",
				"Server heap rise MB",
			})
			local Ranked: { string } = {}
			for Name in Results[Test] do
				table.insert(Ranked, Name)
			end
			table.sort(Ranked, function(A: string, B: string): boolean
				return Median(Results[Test][A].Framerate) > Median(Results[Test][B].Framerate)
			end)
			for _, Name in Ranked do
				local Result = Results[Test][Name]
				local Key = CellKey(Test, Name)
				Rows.Row(
					if Wrong[Key] then `{Name} (wrong data)` else Name,
					Format(Result.Framerate),
					FormatSpread(Result.Framerate),
					string.format("%.0f", Bytes[Key] / math.max(Counted[Key], 1)),
					Format(Result.Bandwidth),
					string.format("%.1f%%", (1 - Received[Key] / math.max(Result.Sent, 1)) * 100),
					Format(Result.Allocated),
					string.format("%.1f", (Rise[Key] or 0) / 1024)
				)
			end
			for _, Name in Harness.Libraries() do
				if Results[Test][Name] == nil then
					Rows.Row(Name, "unsupported", "", "", "", "", "", "")
				end
			end
			table.insert(Out, Rows.Text())
		end
		table.insert(Out, Memory.Text())
		Harness.Print("Throughput results", table.concat(Out, "\n\n"))
		return true
	end)
end

local function Client()
	local Loaded: { [string]: Libraries.Library } = {}
	for _, Name in Harness.Libraries() do
		Loaded[Name] = Libraries.Load(Name)
	end

	local Results: Results = {}
	for _, Test in Harness.Tests() do
		Results[Test] = {}
		for Name, Library in Loaded do
			if table.find(Library.Tests, Test) then
				Results[Test][Name] = { Sent = 0, Framerate = {}, Bandwidth = {}, Allocated = {} }
			end
		end
	end

	for Round = 1, Config.Throughput.Rounds do
		for TestIndex, Test in Harness.Tests() do
			for _, Name in Harness.Shuffled(Harness.Libraries(), Round * 1000 + TestIndex) do
				local Result = Results[Test][Name]
				if Result == nil then
					continue
				end
				print(`Bench: round {Round}, {Test} with {Name}`)
				Harness.Notify("Running", CellKey(Test, Name))
				Measure(Loaded[Name].Fire[Test], Tests.Pools[Test], Result)
				Harness.Drain()
				Harness.Notify("Running", nil)
			end
		end
	end
	Harness.Call("Report", Results, Harness.Memory())
end

return { Server = Server, Client = Client }
