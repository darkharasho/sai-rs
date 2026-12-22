// GENERATED CODE - DO NOT MODIFY BY HAND
// coverage:ignore-file
// ignore_for_file: type=lint, type=warning, deprecated_member_use, deprecated_member_use_from_same_package
// ignore_for_file: unused_element, deprecated_member_use, deprecated_member_use_from_same_package, use_function_type_syntax_for_parameters, unnecessary_const, avoid_init_to_null, invalid_override_different_default_values_named, prefer_expression_function_bodies, annotate_overrides, invalid_annotation_target, unnecessary_question_mark

part of 'api.dart';

// **************************************************************************
// FreezedGenerator
// **************************************************************************

// GENERATED CODE - DO NOT MODIFY BY HAND
// dart format off
T _$identity<T>(T value) => value;
/// @nodoc
mixin _$LinkEvent {





@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is LinkEvent);
}


@override
int get hashCode => runtimeType.hashCode;

@override
String toString() {
    return 'LinkEvent()';
}


}

/// @nodoc
class $LinkEventCopyWith<$Res>  {
$LinkEventCopyWith(LinkEvent _, $Res Function(LinkEvent) __);
}


/// Adds pattern-matching-related methods to [LinkEvent].
extension LinkEventPatterns on LinkEvent {
/// A variant of `map` that fallback to returning `orElse`.
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case final Subclass value:
///     return ...;
///   case _:
///     return orElse();
/// }
/// ```

@optionalTypeArgs TResult maybeMap<TResult extends Object?>({TResult Function( LinkEvent_Snapshot value)?  snapshot,TResult Function( LinkEvent_Event value)?  event,TResult Function( LinkEvent_Lost value)?  lost,required TResult orElse(),}){
final _that = this;
switch (_that) {
case LinkEvent_Snapshot() when snapshot != null:
return snapshot(_that);case LinkEvent_Event() when event != null:
return event(_that);case LinkEvent_Lost() when lost != null:
return lost(_that);case _:
  return orElse();

}
}
/// A `switch`-like method, using callbacks.
///
/// Callbacks receives the raw object, upcasted.
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case final Subclass value:
///     return ...;
///   case final Subclass2 value:
///     return ...;
/// }
/// ```

@optionalTypeArgs TResult map<TResult extends Object?>({required TResult Function( LinkEvent_Snapshot value)  snapshot,required TResult Function( LinkEvent_Event value)  event,required TResult Function( LinkEvent_Lost value)  lost,}){
final _that = this;
switch (_that) {
case LinkEvent_Snapshot():
return snapshot(_that);case LinkEvent_Event():
return event(_that);case LinkEvent_Lost():
return lost(_that);}
}
/// A variant of `map` that fallback to returning `null`.
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case final Subclass value:
///     return ...;
///   case _:
///     return null;
/// }
/// ```

@optionalTypeArgs TResult? mapOrNull<TResult extends Object?>({TResult? Function( LinkEvent_Snapshot value)?  snapshot,TResult? Function( LinkEvent_Event value)?  event,TResult? Function( LinkEvent_Lost value)?  lost,}){
final _that = this;
switch (_that) {
case LinkEvent_Snapshot() when snapshot != null:
return snapshot(_that);case LinkEvent_Event() when event != null:
return event(_that);case LinkEvent_Lost() when lost != null:
return lost(_that);case _:
  return null;

}
}
/// A variant of `when` that fallback to an `orElse` callback.
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case Subclass(:final field):
///     return ...;
///   case _:
///     return orElse();
/// }
/// ```

@optionalTypeArgs TResult maybeWhen<TResult extends Object?>({TResult Function( String field0)?  snapshot,TResult Function( String field0)?  event,TResult Function()?  lost,required TResult orElse(),}) {final _that = this;
switch (_that) {
case LinkEvent_Snapshot() when snapshot != null:
return snapshot(_that.field0);case LinkEvent_Event() when event != null:
return event(_that.field0);case LinkEvent_Lost() when lost != null:
return lost();case _:
  return orElse();

}
}
/// A `switch`-like method, using callbacks.
///
/// As opposed to `map`, this offers destructuring.
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case Subclass(:final field):
///     return ...;
///   case Subclass2(:final field2):
///     return ...;
/// }
/// ```

@optionalTypeArgs TResult when<TResult extends Object?>({required TResult Function( String field0)  snapshot,required TResult Function( String field0)  event,required TResult Function()  lost,}) {final _that = this;
switch (_that) {
case LinkEvent_Snapshot():
return snapshot(_that.field0);case LinkEvent_Event():
return event(_that.field0);case LinkEvent_Lost():
return lost();}
}
/// A variant of `when` that fallback to returning `null`
///
/// It is equivalent to doing:
/// ```dart
/// switch (sealedClass) {
///   case Subclass(:final field):
///     return ...;
///   case _:
///     return null;
/// }
/// ```

@optionalTypeArgs TResult? whenOrNull<TResult extends Object?>({TResult? Function( String field0)?  snapshot,TResult? Function( String field0)?  event,TResult? Function()?  lost,}) {final _that = this;
switch (_that) {
case LinkEvent_Snapshot() when snapshot != null:
return snapshot(_that.field0);case LinkEvent_Event() when event != null:
return event(_that.field0);case LinkEvent_Lost() when lost != null:
return lost();case _:
  return null;

}
}

}

/// @nodoc


class LinkEvent_Snapshot extends LinkEvent {
  const LinkEvent_Snapshot(this.field0): super._();
  

 final  String field0;

/// Create a copy of LinkEvent
/// with the given fields replaced by the non-null parameter values.
@JsonKey(includeFromJson: false, includeToJson: false)
@pragma('vm:prefer-inline')
$LinkEvent_SnapshotCopyWith<LinkEvent_Snapshot> get copyWith => _$LinkEvent_SnapshotCopyWithImpl<LinkEvent_Snapshot>(this, _$identity);



@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is LinkEvent_Snapshot&&(identical(other.field0, field0) || other.field0 == field0));
}


@override
int get hashCode {
    return Object.hash(runtimeType,field0);
}

@override
String toString() {
    return 'LinkEvent.snapshot(field0: $field0)';
}


}

/// @nodoc
abstract mixin class $LinkEvent_SnapshotCopyWith<$Res> implements $LinkEventCopyWith<$Res> {
  factory $LinkEvent_SnapshotCopyWith(LinkEvent_Snapshot value, $Res Function(LinkEvent_Snapshot) _then) = _$LinkEvent_SnapshotCopyWithImpl;
@useResult
$Res call({
 String field0
});




}
/// @nodoc
class _$LinkEvent_SnapshotCopyWithImpl<$Res>
    implements $LinkEvent_SnapshotCopyWith<$Res> {
  _$LinkEvent_SnapshotCopyWithImpl(this._self, this._then);

  final LinkEvent_Snapshot _self;
  final $Res Function(LinkEvent_Snapshot) _then;

/// Create a copy of LinkEvent
/// with the given fields replaced by the non-null parameter values.
@pragma('vm:prefer-inline') $Res call({Object? field0 = null,}) {
  return _then(LinkEvent_Snapshot(
null == field0 ? _self.field0 : field0 // ignore: cast_nullable_to_non_nullable
as String,
  ));
}


}

/// @nodoc


class LinkEvent_Event extends LinkEvent {
  const LinkEvent_Event(this.field0): super._();
  

 final  String field0;

/// Create a copy of LinkEvent
/// with the given fields replaced by the non-null parameter values.
@JsonKey(includeFromJson: false, includeToJson: false)
@pragma('vm:prefer-inline')
$LinkEvent_EventCopyWith<LinkEvent_Event> get copyWith => _$LinkEvent_EventCopyWithImpl<LinkEvent_Event>(this, _$identity);



@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is LinkEvent_Event&&(identical(other.field0, field0) || other.field0 == field0));
}


@override
int get hashCode {
    return Object.hash(runtimeType,field0);
}

@override
String toString() {
    return 'LinkEvent.event(field0: $field0)';
}


}

/// @nodoc
abstract mixin class $LinkEvent_EventCopyWith<$Res> implements $LinkEventCopyWith<$Res> {
  factory $LinkEvent_EventCopyWith(LinkEvent_Event value, $Res Function(LinkEvent_Event) _then) = _$LinkEvent_EventCopyWithImpl;
@useResult
$Res call({
 String field0
});




}
/// @nodoc
class _$LinkEvent_EventCopyWithImpl<$Res>
    implements $LinkEvent_EventCopyWith<$Res> {
  _$LinkEvent_EventCopyWithImpl(this._self, this._then);

  final LinkEvent_Event _self;
  final $Res Function(LinkEvent_Event) _then;

/// Create a copy of LinkEvent
/// with the given fields replaced by the non-null parameter values.
@pragma('vm:prefer-inline') $Res call({Object? field0 = null,}) {
  return _then(LinkEvent_Event(
null == field0 ? _self.field0 : field0 // ignore: cast_nullable_to_non_nullable
as String,
  ));
}


}

/// @nodoc


class LinkEvent_Lost extends LinkEvent {
  const LinkEvent_Lost(): super._();
  






@override
bool operator ==(Object other) {
    return identical(this, other) || (other.runtimeType == runtimeType&&other is LinkEvent_Lost);
}


@override
int get hashCode => runtimeType.hashCode;

@override
String toString() {
    return 'LinkEvent.lost()';
}


}




// dart format on
