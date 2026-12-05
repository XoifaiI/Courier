--!strict

--[=[
	Bench server: starts the server half of the run Config.Run names. The Serialize run is all on the
	server; Throughput and Attack measure here what the client sends.
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Config = require(ReplicatedStorage.Bench.Config)
local Runs = require(ReplicatedStorage.Bench.Runs)

Runs.Load(Config.Run).Server()
