--!strict

--[=[
	Config: which run Play starts (any run Runs names), which libraries and events it covers (nil
	for all), and the Benchmark run's settings. The Benchmark run first times Courier's
	serializer, SerializerRounds rounds, then fires every event EachPerFrame times a frame for
	Seconds per library, Rounds times, pools the samples of all rounds and reports their median and
	P10 to P90. See Runs/Benchmark.luau.

	Return type: the Config table
--]=]

local Runs = require("./Runs")

export type Config = {
	Run: Runs.Name,
	Libraries: { string }?,
	Events: { string }?,
	Benchmark: {
		Seconds: number,
		Rounds: number,
		EachPerFrame: number,
		SerializerRounds: number,
	},
}

local Config: Config = {
	Run = "Benchmark",
	Libraries = { "Courier", "Ion", "IonAOT" },
	Benchmark = {
		Seconds = 3,
		Rounds = 2,
		EachPerFrame = 100,
		SerializerRounds = 9,
	},
}

return Config
