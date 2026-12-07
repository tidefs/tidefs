(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Strings.String ZArith Lia.
Import ListNotations.
(* Only the supervisor supplies the capability channel, argv and both rights.
   Packet and fd checks are observations of Linux; the model does not prove
   PID lifetime, kernel credentials, seal semantics or the supervisor's trust. *)
Inductive guard := Channel | Packet | Rights | Peer | Identity | Ram.
Definition checks := [Channel;Packet;Rights;Peer;Identity;Ram].
Definition allowed (observed:guard->bool) := forallb observed checks.
Theorem all_required obs : allowed obs=true <-> forall g,obs g=true.
Proof. unfold allowed; rewrite forallb_forall;split;intros H g;[apply H;destruct g;simpl;tauto|auto]. Qed.
Inductive phase := Fresh | Handed | Closed.
Inductive effect := Delegate | Stop.
Definition take p obs := match p with Fresh=>if allowed obs then (Handed,Delegate) else (Closed,Stop) | _=>(Closed,Stop) end.
Theorem only_once p obs next obs' : take p obs=(next,Delegate) -> snd(take next obs')=Stop.
Proof. destruct p;unfold take;try discriminate;destruct(allowed obs);intros H;inversion H;reflexivity. Qed.
Theorem denied_before_service obs g : obs g=false -> take Fresh obs=(Closed,Stop).
Proof. intros H;unfold take;destruct(allowed obs) eqn:E;auto. pose proof (proj1 (all_required obs) E g);congruence. Qed.
(* File identity and window remain authorized inputs, never sourced from the
   VMM. Peer's SET_MEM_TABLE matching is deferred to the existing binder. *)
Section Inputs.
 Variables Selection Socket File : Type.
 Definition handoff p obs (s:Selection)(peer:Socket)(ram:File) :=
   match snd(take p obs) with Delegate=>Some(s,peer,ram)|Stop=>None end.
 Theorem selected_only p obs s peer ram args : handoff p obs s peer ram=Some args -> args=(s,peer,ram).
 Proof. unfold handoff;destruct(snd(take p obs));congruence. Qed.
End Inputs.
(* Linux reports socket kinds, flags and credentials. Arithmetic and shape
   checks below refine those observations before a handoff can delegate. *)
Inductive test := LocalInput | SeqPacket | NotListening | TagBytes | Magic
 | NotTruncated | TwoRights | LocalPeer | Stream | NotListener | Connected
 | Blocking | PositivePid | SamePid | Sealed | Regular | Nonempty | Aligned
 | FitsGuest | FitsFile.
Definition tests g := match g with
 | Channel=>[LocalInput;SeqPacket;NotListening] | Packet=>[TagBytes;Magic;NotTruncated]
 | Rights=>[TwoRights] | Peer=>[LocalPeer;Stream;NotListener;Connected;Blocking]
 | Identity=>[PositivePid;SamePid] | Ram=>[Sealed;Regular;Nonempty;Aligned;FitsGuest;FitsFile] end.
Definition attest (f:test->bool) g := forallb f (tests g).
Definition group t := match t with
 | LocalInput|SeqPacket|NotListening=>Channel | TagBytes|Magic|NotTruncated=>Packet
 | TwoRights=>Rights | LocalPeer|Stream|NotListener|Connected|Blocking=>Peer
 | PositivePid|SamePid=>Identity | _=>Ram end.
Lemma covered t : In t (tests (group t)). Proof. destruct t;simpl;tauto. Qed.
Theorem complete_checks f : allowed (attest f)=true <-> forall t,f t=true.
Proof. rewrite all_required. split.
 - intros H t;specialize (H (group t));unfold attest in H;rewrite forallb_forall in H;apply H,covered.
 - intros H g;unfold attest;rewrite forallb_forall;auto.
Qed.
(* Expected PID is trusted, not obtained from the handed socket. *)
Definition identity (expected actual:Z) := Z.ltb 0 expected && Z.eqb actual expected.
Theorem pid_exact e a : identity e a=true <-> (0<e)%Z /\ a=e.
Proof. unfold identity;rewrite andb_true_iff,Z.ltb_lt,Z.eqb_eq;reflexivity. Qed.
Open Scope string_scope.
Definition expr t := match t with
 | LocalInput=>"socket_domain(&input)? == AddressFamily::UNIX" | SeqPacket=>"socket_type(&input)? == SocketType::SEQPACKET" | NotListening=>"!socket_acceptconn(&input)?"
 | TagBytes=>"msg.bytes == 4" | Magic=>"tag == *b""TFS1""" | NotTruncated=>"!msg.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)"
 | TwoRights=>"fds.len() == 2" | LocalPeer=>"socket_domain(&peer)? == AddressFamily::UNIX" | Stream=>"socket_type(&peer)? == SocketType::STREAM" | NotListener=>"!socket_acceptconn(&peer)?" | Connected=>"peer.peer_addr().is_ok()" | Blocking=>"!fcntl_getfl(&peer)?.contains(OFlags::NONBLOCK)"
 | PositivePid=>"pid > 0" | SamePid=>"socket_peercred(&peer)?.pid.as_raw_pid() == pid" | Sealed=>"sealed" | Regular=>"meta.is_file()" | Nonempty=>"window.len != 0" | Aligned=>"window.guest_base % 16 == 0" | FitsGuest=>"window.guest_base.checked_add(window.len).is_some()" | FitsFile=>"window.file_offset.checked_add(window.len).is_some_and(|end| end <= meta.len())" end.
Definition message g := match g with Channel=>"worker requires local seqpacket input"|Packet=>"invalid worker handoff packet"|Rights=>"expected peer and RAM descriptors"|Peer=>"expected a connected blocking Unix stream"|Identity=>"worker peer PID mismatch"|Ram=>"invalid approved RAM window or seals" end.
Definition check_code g := "{ let ok = "++String.concat " && " (List.map expr (tests g))++"; if !ok { return Err(invalid("""++message g++""")); } }".
Set Printing Width 2000.
Redirect "worker-channel" Eval vm_compute in check_code Channel.
Redirect "worker-packet" Eval vm_compute in check_code Packet.
Redirect "worker-rights" Eval vm_compute in check_code Rights.
Redirect "worker-peer" Eval vm_compute in check_code Peer.
Redirect "worker-identity" Eval vm_compute in check_code Identity.
Redirect "worker-ram" Eval vm_compute in check_code Ram.
