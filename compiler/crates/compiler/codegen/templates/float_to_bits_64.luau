local function FloatToBits64(Value: number): (number, number)
	buffer.writef64(FLOAT_BITS, 0, Value)
	return buffer.readu32(FLOAT_BITS, 0), buffer.readu32(FLOAT_BITS, 4)
end
