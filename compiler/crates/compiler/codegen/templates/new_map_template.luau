local function NewMapTemplate(Power: number): { [any]: any }
	local Template = {}
	for Index = 1, bit32.lshift(1, Power) do
		Template[-Index] = true
	end
	table.clear(Template)
	MAP_TEMPLATES[Power] = Template
	return Template
end
