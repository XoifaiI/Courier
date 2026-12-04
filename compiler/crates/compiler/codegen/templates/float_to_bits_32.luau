local function FloatToBits32(Value: number): number
	buffer.writef32(FLOAT_BITS, 0, Value)
	return buffer.readu32(FLOAT_BITS, 0)
end
