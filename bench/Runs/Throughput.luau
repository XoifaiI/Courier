--!strict

--[=[
	Throughput run: how many frames a second each library keeps while the client fires
	Config.Throughput.FiresPerFrame payloads a frame at the server, with what each message costs in
	bytes, bandwidth and client allocation, and how much the server's heap rises. A frame in which
	the collector ran gives no allocation sample, and a column with no samples shows "-".
	The bytes are an estimate from the delivered values (8 for a number, 12 for a Vector3, 1 for a
	boolean, the length of a string or buffer), counted on every remote event under
	ReplicatedStorage and Workspace, so they are exact only for libraries that send buffers.
	Libraries take turns in a shuffled order each round, and the first payload each delivers is
	compared with the one sent. Measures the whole path, remotes and network included, so it is
	noisier than the Codec run. Set Config.Run to "Throughput" and press Play; the server prints
	the results.
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")
local Stats = game:GetService("Stats")

local Harness = require("../Harness")

local WINDOW = 0.25
local NORMAL_FRAMERATE = 60

type Result = {
	Sent: number,
	Framerate: { number },
	Bandwidth: { number },
	Allocated: { number },
}

type Results = { [string]: { [string]: Result } }

local function Size(Value: any, Depth: number): number
	local Kind = typeof(Value)
	if Kind == "buffer" then
		return buffer.len(Value)
	elseif Kind == "string" then
		return #Value
	elseif Kind == "table" and Depth < 16 then
		local Total = 0
		for Key, Field in Value do
			Total += Size(Key, Depth + 1) + Size(Field, Depth + 1)
		end
		return Total
	elseif Kind == "Vector3" then
		return 12
	elseif Kind == "number" then
		return 8
	elseif Kind == "boolean" then
		return 1
	end
	return 4
end

local function ArgumentsSize(...: any): number
	local Total = 0
	for Index = 1, select("#", ...) do
		Total += Size((select(Index, ...)), 0)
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

local function Format(Samples: { number }, Spread: boolean): string
	if #Samples == 0 then
		return "-"
	elseif Spread then
		return `{string.format("%.0f", Percentile(Samples, 10))} to {string.format(
			"%.0f",
			Percentile(Samples, 90)
		)}`
	end
	return string.format("%.0f", Median(Samples))
end

local function Measure(Fire: (any) -> (), Pool: { any }, Result: Result)
	local Fires = Harness.Config.Throughput.FiresPerFrame
	local Count = #Pool
	local Next = 0
	local Tick = Windows(WINDOW)
	local Frames = 0
	local Connection = RunService.PostSimulation:Connect(function(DeltaTime: number)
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
		local Before = gcinfo()
		for _ = 1, Fires do
			Next = Next % Count + 1
			Fire(Pool[Next])
		end
		local After = gcinfo()
		if After >= Before then
			table.insert(Result.Allocated, (After - Before) * 1024 / Fires)
		end
		Result.Sent += Fires
	end)
	task.wait(Harness.Config.Throughput.Seconds)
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
		local Library = Harness.Library(Name)
		for _, Test in Harness.Tests() do
			if not table.find(Library.Tests, Test) then
				continue
			end
			local Key = `{Test}/{Name}`
			local Expected = Harness.Pool(Test)[1]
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
		if Item.Parent == Bench or not (Item:IsA("RemoteEvent") or Item:IsA("UnreliableRemoteEvent")) then
			return
		end
		((Item :: any).OnServerEvent :: RBXScriptSignal):Connect(function(_: Player, ...: any)
			local Key = Running
			if Key and Bytes[Key] then
				Bytes[Key] += ArgumentsSize(...)
			end
		end)
	end
	for _, Root in { ReplicatedStorage, workspace } :: { Instance } do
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
		local Held: { string } = Harness.Libraries()
		table.sort(Held, function(A: string, B: string): boolean
			return ServerMemory[A] + ClientMemory[A] < ServerMemory[B] + ClientMemory[B]
		end)
		local Memory = Harness.Table({ "Memory held after the run", "Server KB", "Client KB" })
		for _, Name in Held do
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
				local Key = `{Test}/{Name}`
				Rows.Row(
					if Wrong[Key] then `{Name} (wrong data)` else Name,
					Format(Result.Framerate, false),
					Format(Result.Framerate, true),
					string.format("%.0f", Bytes[Key] / math.max(Counted[Key], 1)),
					Format(Result.Bandwidth, false),
					string.format("%.1f%%", (1 - Received[Key] / math.max(Result.Sent, 1)) * 100),
					Format(Result.Allocated, false),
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
	local Libraries: { [string]: Harness.Library } = {}
	for _, Name in Harness.Libraries() do
		Libraries[Name] = Harness.Library(Name)
	end

	local Results: Results = {}
	for _, Test in Harness.Tests() do
		Results[Test] = {}
		for Name, Library in Libraries do
			if table.find(Library.Tests, Test) then
				Results[Test][Name] = { Sent = 0, Framerate = {}, Bandwidth = {}, Allocated = {} }
			end
		end
	end

	for Round = 1, Harness.Config.Throughput.Rounds do
		for TestIndex, Test in Harness.Tests() do
			for _, Name in Harness.Shuffled(Harness.Libraries(), Round * 1000 + TestIndex) do
				local Result = Results[Test][Name]
				if Result == nil then
					continue
				end
				print(`Bench: round {Round}, {Test} with {Name}`)
				Harness.Notify("Running", `{Test}/{Name}`)
				Measure(Libraries[Name].Fire[Test], Harness.Pool(Test), Result)
				Harness.Drain()
				Harness.Notify("Running", nil)
			end
		end
	end
	Harness.Call("Report", Results, Harness.Memory())
end

return { Server = Server, Client = Client }
