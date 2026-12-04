local function StreamFullMessage(Stream: Stream): string
	return `Courier: a stream of {StreamCapacity(Stream)} bytes is full and no full handler is set, so the message is dropped; call SetOnFull or make the stream larger`
end
