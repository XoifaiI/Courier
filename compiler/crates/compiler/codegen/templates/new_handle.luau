local function NewHandle(Value: Instance?): InstanceHandle
	if Value == nil then
		return EMPTY_HANDLE
	end
	local Handle = InstanceHandle.new(Value)
	HANDLES[Value] = Handle
	return Handle
end
