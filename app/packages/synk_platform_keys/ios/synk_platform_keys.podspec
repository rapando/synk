Pod::Spec.new do |s|
  s.name             = 'synk_platform_keys'
  s.version          = '0.1.0'
  s.summary          = "Synk's device key (Secure Enclave), key wrapping (Keychain), and Face ID / passcode unlock."
  s.homepage         = 'https://synk.invalid'
  s.license          = { :type => 'Proprietary' }
  s.author           = { 'Synk' => 'dev@synk.invalid' }
  s.source           = { :path => '.' }
  s.source_files     = 'Classes/**/*'
  s.dependency 'Flutter'
  s.platform         = :ios, '15.0'
  s.frameworks       = 'CryptoKit', 'CryptoTokenKit', 'LocalAuthentication', 'Security'
  s.pod_target_xcconfig = { 'DEFINES_MODULE' => 'YES' }
  s.swift_version    = '5.0'
end
