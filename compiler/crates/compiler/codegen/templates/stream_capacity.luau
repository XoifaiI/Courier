local function StreamCapacity(Stream: Stream): number
	return buffer.len(Stream) - HEADER - END_SLACK
end
