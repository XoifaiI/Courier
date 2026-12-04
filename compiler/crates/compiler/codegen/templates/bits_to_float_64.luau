local function BitsToFloat64(Low: number, High: number): number
	buffer.writeu32(FLOAT_BITS, 0, Low)
	buffer.writeu32(FLOAT_BITS, 4, High)
	return buffer.readf64(FLOAT_BITS, 0)
end
