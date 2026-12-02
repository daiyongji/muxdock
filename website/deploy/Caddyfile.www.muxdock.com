www.muxdock.com {
	encode zstd gzip
	root * /opt/muxdock/website/current

	@next_static path /_next/static/*
	header @next_static Cache-Control "public, max-age=31536000, immutable"
	@release_artifacts path /releases/*
	header @release_artifacts Cache-Control "public, max-age=31536000, immutable"
	@update_channels path /channels/*
	header @update_channels Cache-Control "no-store"

	header {
		Content-Security-Policy "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'; upgrade-insecure-requests"
		Referrer-Policy "strict-origin-when-cross-origin"
		X-Content-Type-Options "nosniff"
		Permissions-Policy "camera=(), microphone=(), geolocation=(), payment=(), usb=()"
		Cross-Origin-Opener-Policy "same-origin"
	}

	try_files {path} {path}.html {path}/index.html /404.html
	file_server
}
