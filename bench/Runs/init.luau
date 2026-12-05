--!strict

--[=[
	Runs: the runs Config.Run can name, each a module in this folder with a Server function and,
	where the client has anything to do, a Client function. Load requires a run on first use, so a
	side loads only the run it starts, and this module requires nothing at load, so Config can
	take its Run type from here.

	Return type: the Runs module
	Example usage:
		local Run = Runs.Load(Config.Run)
		Run.Server()
--]=]

export type Run = {
	Server: () -> (),
	Client: (() -> ())?,
}

local NAMES = {
	Throughput = true,
	Attack = true,
	Serialize = true,
}

export type Name = keyof<typeof(NAMES)>

local Runs = {}

function Runs.Load(Name: Name): Run
	local Module = require(script:WaitForChild(Name) :: ModuleScript) :: any
	return Module :: Run
end

return Runs
