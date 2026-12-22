#
# Builds crates/link-mobile with cargokit and links it into the app as a
# static library. The Rust code is reached over FFI only (flutter_rust_bridge).
#
Pod::Spec.new do |s|
  s.name             = 'sai_link_mobile'
  s.version          = '0.0.1'
  s.summary          = 'sai link device side (Rust), for the sai-rs app.'
  s.description      = 'Builds crates/link-mobile with cargokit.'
  s.homepage         = 'https://github.com/darkharasho/sai-rs'
  s.license          = { :type => 'MIT' }
  s.author           = { 'darkharasho' => 'darkharasho@users.noreply.github.com' }

  # Classes/ holds an empty C file so CocoaPods makes a framework.
  s.source           = { :path => '.' }
  s.source_files = 'Classes/**/*'
  s.dependency 'Flutter'
  s.platform = :ios, '16.0'
  s.swift_version = '5.0'

  s.script_phase = {
    :name => 'Build Rust library',
    # Arguments: the crate folder relative to this one, then the lib name.
    :script => 'sh "$PODS_TARGET_SRCROOT/../cargokit/build_pod.sh" ../../../crates/link-mobile sai_link_mobile',
    :execution_position => :before_compile,
    :input_files => ['${BUILT_PRODUCTS_DIR}/cargokit_phony'],
    # Tells Xcode the -force_load library below comes from this step.
    :output_files => ["${BUILT_PRODUCTS_DIR}/libsai_link_mobile.a"],
  }
  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
    # Flutter.framework has no i386 slice.
    'EXCLUDED_ARCHS[sdk=iphonesimulator*]' => 'i386',
    'OTHER_LDFLAGS' => '-force_load ${BUILT_PRODUCTS_DIR}/libsai_link_mobile.a',
  }
end
