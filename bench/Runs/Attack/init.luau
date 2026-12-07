--!strict

--[=[
	Attack run: what each library does with hostile traffic. The client first primes: it sends
	every event's first message in a frame of its own, the next DELTA_MESSAGES - 1 messages of each
	delta event, and every event again EVENTS_PER_BATCH to a frame, and the server keeps what the
	library's remotes carried as samples; then it sends every event's Tests.Largest message, kept
	apart. A library that cannot send a valid message is reported. The client then fires every
	category of Payloads at those remotes (junk, damaged buffers, wrong tables, arguments and
	instances, the largest messages, replays), then sends real messages again to see the library
	still works. The server counts errors, warnings and deliveries Tests.Valid rejects, the longest
	frame and the memory held, by category too, and prints a report that names each event that
	no longer arrives. The attacks and the real messages come from the same player, so state a
	library keeps per player can block that player's later messages.
	The memory columns are sampled once per category and phase, so the peak is the largest of those
	samples, not the peak during the attack.

	Some libraries run with their limits raised or declared, so their columns are not those of the
	shipped defaults: Courier's MaxFrameBytes (Libraries/Courier.luau), QuickNet's rate limit and
	its MaxCallsPerFrame and MaxPacketSize (Libraries/QuickNet.luau, fetch.sh). Set Config.Run to
	"Attack" and press Play.
--]=]

local LogService = game:GetService("LogService")
local RunService = game:GetService("RunService")

local Harness = require("../Harness")
local Libraries = require("../Libraries")
local Tests = require("../Tests")
local Payloads = require("@self/Payloads")

type Payload = Payloads.Payload

local SAMPLES_PER_REMOTE = 512
local DELTA_MESSAGES = 3
local EVENTS_PER_BATCH = 10
local FIRES_PER_FRAME = 25
local FRAMES_AFTER_SEND = 3
local FRAMES_BETWEEN_EVENTS = 1
local SECONDS_AFTER_CATEGORY = 0.25
local SECONDS_AFTER_LIVE = 0.3

type Phase = "Prime" | "PrimeLargest" | "Attack" | "Live" | "Done"

type Category = {
	Base: number,
	Peak: number,
	Sent: number,
	Errors: number,
	Invalid: number,
	LongestFrame: number,
}

type Report = {
	Categories: { [string]: Category },
	Errors: number,
	Warnings: number,
	FirstError: string?,
	Delivered: number,
	Invalid: number,
	InvalidByEvent: { [string]: number },
	FirstInvalid: string?,
	Unsendable: { string },
	Live: { [string]: true },
	Expected: { string },
	LongestFrame: number,
	HeldBefore: number,
	HeldPeak: number,
	HeldAfter: number,
}

local function Remotes(): { [Instance]: boolean }
	local Found: { [Instance]: boolean } = {}
	for _, Root in Harness.Roots() do
		for _, Item in Root:GetDescendants() do
			if Item:IsA("BaseRemoteEvent") or Item:IsA("RemoteFunction") then
				Found[Item] = true
			end
		end
	end
	return Found
end

local function Describe(Value: any, Depth: number?): string
	local Level = Depth or 0
	if type(Value) ~= "table" then
		local Text = if type(Value) == "string" then string.format("%q", string.sub(Value, 1, 20)) else tostring(Value)
		return `{typeof(Value)} {Text}`
	end
	if Level >= 2 then
		return "table"
	end
	local Parts = {}
	for Key, Field in Value do
		table.insert(Parts, `{tostring(Key)}={Describe(Field, Level + 1)}`)
		if #Parts >= 3 then
			table.insert(Parts, "...")
			break
		end
	end
	return `\{{table.concat(Parts, ", ")}\}`
end

local function Worst(Report: Report): string
	local Name, Growth, Sent = "none", 0, 0
	for Attack, Category in Report.Categories do
		if Category.Peak - Category.Base > Growth then
			Name, Growth, Sent = Attack, Category.Peak - Category.Base, Category.Sent
		end
	end
	if Growth == 0 then
		return "none"
	end
	local Ratio = Growth * 1024 / math.max(Sent, 1)
	return string.format("%s: +%.1f MB from %.1f KB sent (%.0fx)", Name, Growth / 1024, Sent / 1024, Ratio)
end

local function Names(Events: { Tests.Event }): { string }
	local List: { string } = {}
	for Index, Event in Events do
		List[Index] = Event.Name
	end
	return List
end

local function MissingFrom(Report: Report): { string }
	local Missing = {}
	for _, Name in Report.Expected do
		if not Report.Live[Name] then
			table.insert(Missing, Name)
		end
	end
	return Missing
end

local function ByEventText(Report: Report): string
	local Names: { string } = {}
	for Name in Report.InvalidByEvent do
		table.insert(Names, Name)
	end
	table.sort(Names, function(A: string, B: string): boolean
		return Report.InvalidByEvent[A] > Report.InvalidByEvent[B]
	end)
	local Parts: { string } = {}
	for _, Name in Names do
		table.insert(Parts, `{Name} {Report.InvalidByEvent[Name]}`)
	end
	return table.concat(Parts, ", ")
end

local function Server()
	local Owned: { [string]: { Instance } } = {}
	local Samples: { [Instance]: { Payload } } = {}
	local LargestSamples: { [Instance]: { Payload } } = {}
	local Reports: { [string]: Report } = {}
	local Current: { Phase: Phase?, Tool: string, Category: Category? } = { Phase = nil, Tool = "", Category = nil }

	local Baseline = Remotes()
	for _, Tool in Harness.Libraries() do
		local Before = Remotes()
		local Library = Libraries.Load(Tool)
		local Events = Harness.Events()
		for _, Event in Events do
			Library.On(Event.Name, function(_: Player, ...: any)
				if Current.Tool ~= Tool then
					return
				end
				local Report = Reports[Tool]
				if Current.Phase == "Attack" then
					Report.Delivered += 1
					local Message = table.pack(...) :: any
					if not Tests.Valid(Event, Message, Library.Form) then
						Report.Invalid += 1
						Report.InvalidByEvent[Event.Name] = (Report.InvalidByEvent[Event.Name] or 0) + 1
						if Current.Category then
							Current.Category.Invalid += 1
						end
						if Report.FirstInvalid == nil then
							Report.FirstInvalid = `{Event.Name}: {Describe(Message)}`
						end
					end
				elseif Current.Phase == "Live" then
					Report.Live[Event.Name] = true
				end
			end)
		end
		local Mine = {}
		for Item in Remotes() do
			if not Before[Item] then
				table.insert(Mine, Item)
			end
		end
		Owned[Tool] = Mine
		Reports[Tool] = {
			Categories = {},
			Errors = 0,
			Warnings = 0,
			Delivered = 0,
			Invalid = 0,
			InvalidByEvent = {},
			Unsendable = {},
			Live = {},
			Expected = Names(Events),
			LongestFrame = 0,
			HeldBefore = 0,
			HeldPeak = 0,
			HeldAfter = 0,
		}
	end
	for Tool, Items in Owned do
		local Runtime = Libraries.Runtime(Tool)
		if Runtime then
			for Item in Baseline do
				if Item:IsDescendantOf(Runtime) then
					table.insert(Items, Item)
				end
			end
		end
	end

	for Tool, Items in Owned do
		for _, Item in Items do
			if Item:IsA("RemoteFunction") then
				continue
			end
			local List: { Payload } = {}
			local Large: { Payload } = {}
			Samples[Item] = List
			LargestSamples[Item] = Large
			local Event = (Item :: any).OnServerEvent :: RBXScriptSignal
			Event:Connect(function(_: Player, ...: any)
				if Current.Tool ~= Tool then
					return
				end
				local Into = if Current.Phase == "Prime"
					then List
					elseif Current.Phase == "PrimeLargest" then Large
					else nil
				if Into and #Into < SAMPLES_PER_REMOTE then
					table.insert(Into, table.pack(...) :: any)
				end
			end)
		end
	end

	LogService.MessageOut:Connect(function(Message: string, MessageType: Enum.MessageType)
		local Report = Reports[Current.Tool]
		if Report == nil or (Current.Phase ~= "Attack" and Current.Phase ~= "Live") then
			return
		end
		if MessageType == Enum.MessageType.MessageError then
			Report.Errors += 1
			if Current.Category then
				Current.Category.Errors += 1
			end
			if Report.FirstError == nil then
				Report.FirstError = string.sub(Message, 1, 120)
			end
		elseif MessageType == Enum.MessageType.MessageWarning then
			Report.Warnings += 1
		end
	end)

	RunService.Heartbeat:Connect(function(DeltaTime: number)
		local Report = Reports[Current.Tool]
		if Report == nil or Current.Phase ~= "Attack" then
			return
		end
		Report.LongestFrame = math.max(Report.LongestFrame, DeltaTime)
		local Category = Current.Category
		if Category then
			Category.Peak = math.max(Category.Peak, gcinfo())
			Category.LongestFrame = math.max(Category.LongestFrame, DeltaTime)
		end
	end)

	Harness.Handle("Phase", function(_: Player, Phase: Phase, Tool: string)
		Current.Category = nil
		local Report = Reports[Tool]
		if Phase == "Attack" then
			Report.HeldBefore = Harness.MemoryOf(Tool)
			Report.HeldPeak = Report.HeldBefore
		elseif Phase == "Done" then
			Report.HeldAfter = Harness.MemoryOf(Tool)
		end
		Current.Phase = Phase
		Current.Tool = Tool
		return true
	end)

	Harness.Handle("Category", function(_: Player, Name: string)
		local Heap = gcinfo()
		local Category = { Base = Heap, Peak = Heap, Sent = 0, Errors = 0, Invalid = 0, LongestFrame = 0 }
		Reports[Current.Tool].Categories[Name] = Category
		Current.Category = Category
		return true
	end)

	Harness.Handle("Sent", function(_: Player, Bytes: number)
		local Category = Current.Category
		if Category then
			Category.Sent += Bytes
		end
		local Report = Reports[Current.Tool]
		Report.HeldPeak = math.max(Report.HeldPeak, Harness.MemoryOf(Current.Tool))
		return true
	end)

	Harness.Handle("Unsendable", function(_: Player, Event: string, Problem: string)
		table.insert(Reports[Current.Tool].Unsendable, `{Event} ({string.sub(Problem, 1, 80)})`)
		return true
	end)

	local function Carried(Taken: { Payload }?): { any }
		local Kept = {}
		for _, Sample in Taken or {} do
			table.insert(Kept, { Count = Sample.n, Args = table.move(Sample, 1, Sample.n, 1, {}) })
		end
		return Kept
	end

	Harness.Handle("Samples", function(_: Player, Tool: string)
		local Targets = {}
		for _, Item in Owned[Tool] do
			table.insert(
				Targets,
				{ Remote = Item, Samples = Carried(Samples[Item]), Largest = Carried(LargestSamples[Item]) }
			)
		end
		return Targets
	end)

	Harness.Handle("Report", function()
		Current.Phase = nil
		local Results = Harness.Table({
			"Tool",
			"Server errors",
			"Warnings",
			"Bad values handed to the game",
			"Values handed to the game",
			"Works after",
			"Longest frame (ms)",
			"Library memory before (KB)",
			"Library memory peak (KB)",
			"Library memory after (KB)",
			"Worst heap spike",
		})
		local Examples: { string } = {}
		for _, Tool in Harness.Libraries() do
			local Report = Reports[Tool]
			local Missing = MissingFrom(Report)
			Results.Row(
				Tool,
				tostring(Report.Errors),
				tostring(Report.Warnings),
				tostring(Report.Invalid),
				tostring(Report.Delivered),
				if #Missing == 0 then "yes" else `no ({#Report.Expected - #Missing}/{#Report.Expected})`,
				string.format("%.0f", Report.LongestFrame * 1000),
				string.format("%.0f", Report.HeldBefore / 1024),
				string.format("%.0f", Report.HeldPeak / 1024),
				string.format("%.0f", Report.HeldAfter / 1024),
				Worst(Report)
			)
			if Report.FirstError then
				table.insert(Examples, `- {Tool} error: {Report.FirstError}`)
			end
			if Report.FirstInvalid then
				table.insert(Examples, `- {Tool} handed the game: {Report.FirstInvalid}`)
			end
			local ByEvent = ByEventText(Report)
			if ByEvent ~= "" then
				table.insert(Examples, `- {Tool} bad values by event: {ByEvent}`)
			end
			if #Missing > 0 then
				table.insert(Examples, `- {Tool} stopped delivering: {table.concat(Missing, ", ")}`)
			end
			if #Report.Unsendable > 0 then
				table.insert(Examples, `- {Tool} could not send: {table.concat(Report.Unsendable, ", ")}`)
			end
		end
		local Columns = { "Errors / bad values / longest frame ms, by attack" }
		for _, Name in Payloads.CATEGORIES do
			table.insert(Columns, Name)
		end
		local ByAttack = Harness.Table(Columns)
		for _, Tool in Harness.Libraries() do
			local Cells = { Tool }
			for _, Name in Payloads.CATEGORIES do
				local Category = Reports[Tool].Categories[Name]
				table.insert(
					Cells,
					if Category
						then string.format(
							"%d / %d / %.0f",
							Category.Errors,
							Category.Invalid,
							Category.LongestFrame * 1000
						)
						else "-"
				)
			end
			ByAttack.Row(table.unpack(Cells))
		end
		Harness.Print("Attack results", `{Results.Text()}\n\n{ByAttack.Text()}\n\n{table.concat(Examples, "\n")}`)
		return true
	end)
end

local function Client()
	local function Frames(Count: number)
		for _ = 1, Count do
			RunService.Heartbeat:Wait()
		end
	end

	local function Fire(Remote: Instance, Payload: Payload)
		local function Send()
			local Target = Remote :: any
			local Ok, Error = pcall(function()
				if Payload.n > 7997 then
					if Remote:IsA("RemoteFunction") then
						return Target:InvokeServer(
							Payload[1],
							Payload[2],
							Payload[3],
							Payload[4],
							table.unpack(Payload, 5, Payload.n)
						)
					else
						Target:FireServer(
							Payload[1],
							Payload[2],
							Payload[3],
							Payload[4],
							table.unpack(Payload, 5, Payload.n)
						)
					end
				else
					if Remote:IsA("RemoteFunction") then
						return Target:InvokeServer(table.unpack(Payload, 1, Payload.n))
					else
						Target:FireServer(table.unpack(Payload, 1, Payload.n))
					end
				end
			end)
			if not Ok then
				warn(`Bench client rejection: {Remote:GetFullName()} n={Payload.n}: {Error}`)
			end
		end
		if Remote:IsA("RemoteFunction") then
			task.spawn(Send)
		else
			Send()
		end
	end

	local function Send(Library: Libraries.Library, Event: Tests.Event, Message: Tests.Message)
		local Ok, Problem = pcall(Library.Fire[Event.Name], Tests.Shape(Event, Message, Library.Form))
		if not Ok then
			Harness.Call("Unsendable", Event.Name, tostring(Problem))
		end
	end

	local function SendEach(Library: Libraries.Library)
		for _, Event in Harness.Events() do
			Send(Library, Event, Tests.Pool(Event)[1])
			Frames(FRAMES_BETWEEN_EVENTS)
		end
		Frames(FRAMES_AFTER_SEND)
	end

	local function Prime(Library: Libraries.Library, Tool: string)
		local Events = Harness.Events()
		Harness.Call("Phase", "Prime", Tool)
		SendEach(Library)
		for _, Event in Events do
			if Event.Delta then
				for At = 2, DELTA_MESSAGES do
					Send(Library, Event, Tests.Pool(Event)[At])
					Frames(FRAMES_BETWEEN_EVENTS)
				end
			end
		end
		for First = 1, #Events, EVENTS_PER_BATCH do
			for Index = First, math.min(First + EVENTS_PER_BATCH - 1, #Events) do
				Send(Library, Events[Index], Tests.Pool(Events[Index])[1])
			end
			Frames(FRAMES_BETWEEN_EVENTS)
		end
		Frames(FRAMES_AFTER_SEND)
		Harness.Call("Phase", "PrimeLargest", Tool)
		for _, Event in Events do
			Send(Library, Event, Tests.Largest(Event))
			Frames(FRAMES_BETWEEN_EVENTS)
		end
		Frames(FRAMES_AFTER_SEND)
	end

	local function Rebuilt(Carried: { any }): { Payload }
		local Out: { Payload } = {}
		for _, Sample in Carried do
			local Payload = Sample.Args :: Payload
			Payload.n = Sample.Count
			table.insert(Out, Payload)
		end
		return Out
	end

	for _, Tool in Harness.Libraries() do
		print(`Bench: attacking {Tool}`)
		local Library = Libraries.Load(Tool)
		Prime(Library, Tool)
		local Targets = Harness.Call("Samples", Tool) :: { any }
		for _, Target in Targets do
			Target.Samples = Rebuilt(Target.Samples)
			Target.Largest = Rebuilt(Target.Largest)
		end
		Harness.Call("Phase", "Attack", Tool)
		for _, Category in Payloads.CATEGORIES do
			Harness.Call("Category", Category)
			local Sent = 0
			for _, Target in Targets do
				for Count, Payload in Payloads.Build(Category, Target) do
					Fire(Target.Remote, Payload)
					Sent += Harness.Size(Payload)
					if Count % FIRES_PER_FRAME == 0 then
						RunService.Heartbeat:Wait()
					end
				end
			end
			Frames(FRAMES_AFTER_SEND)
			Harness.Call("Sent", Sent)
			task.wait(SECONDS_AFTER_CATEGORY)
		end
		Harness.Call("Phase", "Live", Tool)
		SendEach(Library)
		task.wait(SECONDS_AFTER_LIVE)
		Harness.Call("Phase", "Done", Tool)
	end
	Harness.Call("Report")
end

return { Server = Server, Client = Client }
