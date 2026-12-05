(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require VolumeIoReply.
Local Open Scope string_scope.
Definition arm c := match VolumeIoReply.classify c with VolumeIoReply.NoSpace=>"BackendError::NoSpace"|VolumeIoReply.RoFs=>"BackendError::ReadOnly"|VolumeIoReply.Io _=>match c with VolumeIoReply.System _=>"BackendError::Io(e)"|_=>"BackendError::Io(std::io::Error::other(e))" end end.
Definition render := "match e {
    Error::NoSpace | Error::ProfileLimit => "++arm VolumeIoReply.Full++",
    Error::ReadOnly => "++arm VolumeIoReply.ReadOnly++",
    Error::Io(e) => "++arm (VolumeIoReply.System None)++",
    e => "++arm VolumeIoReply.Integrity++",
}".
Set Printing Width 2000.
Redirect "volume-io-reply" Eval vm_compute in render.
