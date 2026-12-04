--!strict

--[=[
	Bench client: starts the client half of the run Config.Run names, which sends what the server
	measures. The Codec run has nothing to do here.
--]=]

local Config = require("./Config")

local RUNS = {
	Throughput = require("./Runs/Throughput"),
	Attack = require("./Runs/Attack"),
	Codec = require("./Runs/Codec"),
}

RUNS[Config.Run].Client()
