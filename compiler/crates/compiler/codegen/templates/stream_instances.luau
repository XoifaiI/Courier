local function StreamInstances(Stream: Stream): { any }
	local Instances = STREAM_INSTANCES[Stream]
	if Instances == nil then
		Instances = table.create(64)
		STREAM_INSTANCES[Stream] = Instances
	end
	return Instances
end
