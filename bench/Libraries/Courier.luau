--!strict

--[=[
	Courier: fires and listens for each event through Courier, for the Benchmark and Attack runs.
	An @soa list goes as columns, so its form has Columns set.
	It raises Config.MaxFrameBytes to BENCH_MAX_FRAME_BYTES before the side's generated module is
	required, so the Attack run meets Courier with a larger frame limit than its default.

	Return type: the Courier Library
--]=]

local RunService = game:GetService("RunService")

local Adapter = require("./Adapter")
local Libraries = require("../Libraries")

local BENCH_MAX_FRAME_BYTES = 16777216

local Runtime = assert(Libraries.Runtime("Courier"), "Bench: Courier has no runtime")
assert(Runtime:IsA("ModuleScript"), "Bench: the Courier runtime is not a module")
local Config = (require(Runtime) :: any).Config
Config.MaxFrameBytes = BENCH_MAX_FRAME_BYTES

local Net = if RunService:IsServer() then require("../Vendor/courier/Server") else require("../Vendor/courier/Client")
return Adapter.Generated(Net :: any, { Columns = true, DeepColumns = true })
