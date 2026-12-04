local function CannotFitMessage(Stream: Stream, Message: string): string
	return `Courier: {Message} cannot fit a stream of {StreamCapacity(Stream)} bytes even when empty, so it is dropped`
end
