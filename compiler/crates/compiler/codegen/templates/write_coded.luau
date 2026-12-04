local function WriteCoded(Stream: Stream, Cursor: number, Value: number, Order: number): number
	local Shifted = Value + bit32.lshift(1, Order)
	local PayloadBits = 31 - bit32.countlz(Shifted)
	local Zeros = PayloadBits - Order
	local Low = Shifted - bit32.lshift(1, PayloadBits)
	if Zeros + Zeros + Order < WINDOW_BITS then
		return AppendBits(
			Stream,
			Cursor,
			bit32.lshift(1, Zeros) + Low * bit32.lshift(2, Zeros),
			Zeros + 1 + PayloadBits
		)
	end
	while Zeros > WINDOW_BITS - 1 do
		Cursor = AppendBits(Stream, Cursor, 0, WINDOW_BITS - 1)
		Zeros -= WINDOW_BITS - 1
	end
	Cursor = AppendBits(Stream, Cursor, bit32.lshift(1, Zeros), Zeros + 1)
	while PayloadBits > 0 do
		local Take = math.min(PayloadBits, 16)
		Cursor = AppendBits(Stream, Cursor, bit32.band(Low, bit32.lshift(1, Take) - 1), Take)
		Low = bit32.rshift(Low, Take)
		PayloadBits -= Take
	end
	return Cursor
end
