--!strict

--[=[
	Libraries: the facts about each library the runs can drive, and its adapter, which fires an
	event's message and listens for it on the server. Every library sends all of Tests.Events. A
	library is available when its vendored copy exists (fetch.sh makes them). Each entry holds:
	- Vendor: the folder under Vendor that holds the library.
	- Runtime: the child of ReplicatedStorage that holds the library's runtime, if it has one.
	- Generated: true for a library whose Vendor folder holds a generated Client and Server module,
	  whose events fire with Net[Event].Fire and listen with Net[Event].On. Adapter.GeneratedFolder
	  wraps it.
	A library with no Generated has its own adapter module here, named for it.

	Return type: the Libraries module
	Example usage:
		local Library = Libraries.Load("Blink")
		Library.On("Move", Handler)
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Adapter = require("@self/Adapter")

export type Library = Adapter.Library

type Entry = {
	Vendor: string,
	Runtime: string?,
	Generated: boolean?,
}

local ROOT = assert(script.Parent, "Bench: Libraries has no parent")

local ENTRIES: { [string]: Entry } = {
	Blink = { Vendor = "blink", Generated = true },
	BlinkBlox = { Vendor = "blinkblox", Generated = true },
	Courier = { Vendor = "courier", Runtime = "Courier" },
	Ion = { Vendor = "ion" },
	IonAOT = { Vendor = "ionaot" },
	NetRayCompile = { Vendor = "netraycompile", Generated = true },
	QuickNet = { Vendor = "quicknet" },
	Satset = { Vendor = "satset" },
}

local Loaded: { [string]: Library } = {}

local function EntryOf(Name: string): Entry
	local Entry = ENTRIES[Name]
	if Entry == nil then
		error(`Bench: there is no library called {Name}`)
	end
	return Entry
end

local function VendorFolder(): Instance?
	return ROOT:FindFirstChild("Vendor")
end

local Libraries = {}

function Libraries.Available(): { string }
	local Vendor = VendorFolder()
	local Names = {}
	for Name, Entry in ENTRIES do
		if Vendor and Vendor:FindFirstChild(Entry.Vendor) then
			table.insert(Names, Name)
		end
	end
	table.sort(Names)
	return Names
end

function Libraries.Load(Name: string): Library
	local Library = Loaded[Name]
	if Library == nil then
		local Entry = EntryOf(Name)
		local Vendor = VendorFolder()
		if Entry.Generated and Vendor then
			Library = Adapter.GeneratedFolder(Vendor:WaitForChild(Entry.Vendor))
		else
			local Module = require(script:WaitForChild(Name) :: ModuleScript) :: any
			Library = Module :: Library
		end
		Loaded[Name] = Library
	end
	return Library
end

function Libraries.Runtime(Name: string): Instance?
	local Runtime = EntryOf(Name).Runtime
	if Runtime == nil then
		return nil
	end
	return ReplicatedStorage:WaitForChild(Runtime)
end

function Libraries.Modules(Name: string): { string }
	local Entry = EntryOf(Name)
	local Out: { string } = {}
	local Own = script:FindFirstChild(Name)
	if Own then
		table.insert(Out, Own:GetFullName())
	end
	local Vendor = VendorFolder()
	if Vendor then
		table.insert(Out, `{Vendor:GetFullName()}.{Entry.Vendor}`)
	end
	if Entry.Runtime then
		table.insert(Out, `{ReplicatedStorage.Name}.{Entry.Runtime}`)
	end
	return Out
end

return Libraries
