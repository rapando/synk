Pod::Spec.new do |s|
  s.name             = 'synk_platform_keys'
  s.version          = '0.1.0'
  s.summary          = "Synk's device key (Secure Enclave / Keychain), key wrapping, and unlock."
  s.homepage         = 'https://synk.invalid'
  s.license          = { :type => 'Proprietary' }
  s.author           = { 'Synk' => 'dev@synk.invalid' }
  s.source           = { :path => '.' }
  s.source_files     = 'Classes/**/*'
  s.dependency 'FlutterMacOS'
  s.platform         = :osx, '12.0'
  s.frameworks       = 'CryptoKit', 'LocalAuthentication', 'Security'
  s.pod_target_xcconfig = { 'DEFINES_MODULE' => 'YES' }
  s.swift_version    = '5.0'
end
