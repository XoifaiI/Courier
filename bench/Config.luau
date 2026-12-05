--!strict

--[=[
	Config: which run Play starts (any run Runs names), which libraries and tests it covers (nil
	for all), and each run's own settings. Throughput fires FiresPerFrame payloads a frame for
	Seconds per library and test, Rounds times, pools the samples of all rounds and reports their
	median and P10 to P90. Serialize reports the mean of Rounds timings per library and test, by
	design: see Runs/Serialize/init.luau.

	Return type: the Config table
--]=]

local Runs = require("./Runs")

export type Config = {
	Run: Runs.Name,
	Libraries: { string }?,
	Tests: { string }?,
	Throughput: {
		Seconds: number,
		Rounds: number,
		FiresPerFrame: number,
	},
	Serialize: {
		Rounds: number,
	},
}

local Config: Config = {
	Run = "Serialize",
	Throughput = {
		Seconds = 1,
		Rounds = 2,
		FiresPerFrame = 250,
	},
	Serialize = {
		Rounds = 9,
	},
}

return Config
