local function BitsToFloat32(Bits: number): number
	buffer.writeu32(FLOAT_BITS, 0, Bits)
	return buffer.readf32(FLOAT_BITS, 0)
end
