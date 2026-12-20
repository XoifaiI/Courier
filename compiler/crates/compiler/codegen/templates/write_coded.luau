local function WriteCoded(Stream: Stream, Cursor: number, Value: number, Order: number): number
	local Shifted = Value + bit32.lshift(1, Order)
	local PayloadBits = 31 - bit32.countlz(Shifted)
	local Zeros = PayloadBits - Order
	local Low = Shifted - bit32.lshift(1, PayloadBits)
	local Length = Zeros + 1 + PayloadBits
	if Length <= WINDOW_BITS then
		return AppendBits(Stream, Cursor, bit32.bor(bit32.lshift(1, Zeros), bit32.lshift(Low, Zeros + 1)), Length)
	end
	return WriteCodedSlow(Stream, Cursor, Low, Zeros, PayloadBits)
end
