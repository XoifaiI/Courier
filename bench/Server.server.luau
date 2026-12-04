--!strict

--[=[
	Bench server: starts the server half of the run Config.Run names. The Codec run is all on the
	server; Throughput and Attack measure here what the client sends.
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Config = require(ReplicatedStorage.Bench.Config)

local RUNS = {
	Throughput = require(ReplicatedStorage.Bench.Runs.Throughput),
	Attack = require(ReplicatedStorage.Bench.Runs.Attack),
	Codec = require(ReplicatedStorage.Bench.Runs.Codec),
}

RUNS[Config.Run].Server()
