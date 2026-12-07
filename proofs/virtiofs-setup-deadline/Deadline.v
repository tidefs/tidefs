(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith PeanoNat Bool List Lia Strings.String.
Import ListNotations.
Inductive phase := Runtime | Setup | Retired.
Inductive decision := Unbounded | Wait | Finish | Timeout.
Definition choose p expired first := match p,expired,first with
 | Runtime,_,_=>Unbounded | _,false,_=>Wait | Retired,true,true=>Finish | _,_,_=>Timeout end.
Definition at_time p deadline now first := choose p (Nat.leb deadline now) first.
Theorem setup_before_only d n first : at_time Setup d n first=Wait <-> n<d.
Proof. unfold at_time; destruct (d<=?n) eqn:E; [apply Nat.leb_le in E|apply Nat.leb_gt in E];cbn;split;intros;try discriminate;try reflexivity;lia. Qed.
Theorem expired_setup d n first : d<=n -> at_time Setup d n first=Timeout.
Proof. intros H;apply Nat.leb_le in H;unfold at_time;rewrite H;reflexivity. Qed.
Theorem retired_at_boundary d n first : d<=n -> at_time Retired d n first=(if first then Finish else Timeout).
Proof. intros H;apply Nat.leb_le in H;unfold at_time;rewrite H;destruct first;reflexivity. Qed.
Theorem runtime_not_setup d n first : at_time Runtime d n first=Unbounded.
Proof. reflexivity. Qed.
(* Each observation uses the attachment's original deadline, including the
   last observation before releasing the negotiated socket. No progress event
   (read, reply, retry, or delivered setup message) buys a new budget. *)
Inductive admits (deadline:nat) : list nat -> Prop :=
 | empty : admits deadline []
 | step n ns : at_time Setup deadline n false=Wait -> admits deadline ns -> admits deadline (n::ns).
Theorem every_step_before d ns : admits d ns <-> Forall (fun n=>n<d) ns.
Proof.
 split;intro H;induction H.
 - constructor.
 - constructor;[apply (proj1 (setup_before_only d _ false));assumption|assumption].
 - constructor.
 - constructor;[apply (proj2 (setup_before_only d _ false));assumption|assumption].
Qed.
(* The observation site carries no peer-supplied values. Starting a frame
   is the only point where retirement can finish on silence. *)
Inductive site := NextMessage | FirstByte | HeaderTail | BodyTail | ReplyWrite | Delivery | SocketRelease.
Definition first_at s := match s with FirstByte=>true | _=>false end.
Definition observe p expired s :=
 let d:=choose p expired (first_at s) in (d,match d with Timeout=>Some(p,s)|_=>None end).
Theorem unchanged p expired s : fst (observe p expired s)=choose p expired (first_at s).
Proof. reflexivity. Qed.
Theorem timeout_exact p expired s ph loc : snd (observe p expired s)=Some(ph,loc) <->
 choose p expired (first_at s)=Timeout /\ ph=p /\ loc=s.
Proof. unfold observe;destruct (choose p expired (first_at s));cbn;split;intros H;
 try discriminate;try (destruct H as [H _];discriminate);inversion H;intuition congruence. Qed.
Theorem retirement_finish s : fst (observe Retired true s)=Finish <-> s=FirstByte.
Proof. destruct s;cbn;intuition discriminate. Qed.
Open Scope string_scope.
(* Rust samples a monotonic Instant; Duration::ZERO is saturated subtraction
   at or after the absolute deadline. Linux clock, poll and syscalls are external. *)
Definition rust p := match p with Runtime=>"ControlBudget::Runtime"|Setup=>"ControlBudget::Setup(_)"|Retired=>"ControlBudget::Retired(_)" end.
Definition tag p := match p with Setup=>"setup" | Retired=>"retirement" | Runtime=>"runtime" end.
Definition name s := match s with NextMessage=>"checking for next setup message"|FirstByte=>"waiting for frame start"|HeaderTail=>"reading frame header"|BodyTail=>"reading frame body"|ReplyWrite=>"writing reply"|Delivery=>"checking setup result"|SocketRelease=>"releasing negotiated socket" end.
Definition variant s := match s with NextMessage=>"NextMessage"|FirstByte=>"FirstByte"|HeaderTail=>"HeaderTail"|BodyTail=>"BodyTail"|ReplyWrite=>"ReplyWrite"|Delivery=>"Delivery"|SocketRelease=>"SocketRelease" end.
Definition site_arm s := "ControlSite::"++variant s++" => ("++(if first_at s then "true" else "false")++", """++name s++"""), ".
Definition result p d := match d with Unbounded=>"Ok(Allowance::Unbounded)"|Wait=>"Ok(Allowance::Wait(remaining))"|Finish=>"Ok(Allowance::Finished)"|Timeout=>"Err(io::Error::new(io::ErrorKind::TimedOut, format!("""++tag p++" control deadline expired: {label}"")))" end.
Definition arm p (expired first:bool) := "("++rust p++", "++(if expired then "true" else "false")++", "++(if first then "true" else "false")++") => "++result p (choose p expired first)++", ".
Definition arms p := List.flat_map (fun e=>List.map (arm p e) [true;false]) [true;false].
Set Printing Width 3000.
Redirect "control-deadline" Eval vm_compute in ("match (self, remaining.is_zero(), first) { "++String.concat "" (List.flat_map arms [Runtime;Setup;Retired])++"}").

Redirect "control-site" Eval vm_compute in ("match self { "++String.concat "" (List.map site_arm [NextMessage;FirstByte;HeaderTail;BodyTail;ReplyWrite;Delivery;SocketRelease])++"}").
