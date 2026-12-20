local function UnpackUnit(A: number, B: number, InvHalf: number): Vector3
	local X, Y = A * InvHalf - 1, B * InvHalf - 1
	local AbsX, AbsY = math.abs(X), math.abs(Y)
	local Z = 1 - AbsX - AbsY
	if Z < 0 then
		X, Y = if X >= 0 then 1 - AbsY else AbsY - 1, if Y >= 0 then 1 - AbsX else AbsX - 1
	end
	return vector.normalize(Vector3.new(X, Y, Z))
end
