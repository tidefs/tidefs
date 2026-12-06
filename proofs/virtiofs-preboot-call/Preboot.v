(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List Strings.String.
Import ListNotations.
Inductive bit := Owned | Protocol | Unselected | IsNotifier.
Definition bits := [Owned;Protocol;Unselected;IsNotifier].
Definition eval owned protocol device call b := match b with Owned=>owned|Protocol=>protocol|Unselected=>negb device|IsNotifier=>call end.
Definition early o p d c := forallb (eval o p d c) bits.
Theorem early_exact o p d c : early o p d c=true <-> o=true /\ p=true /\ d=false /\ c=true.
Proof. destruct o,p,d,c;cbn;intuition congruence. Qed.
Inductive slot := Empty | Parked (fd:nat) | Provisional (fd:nat) | Selected (fd:nat).
Definition park s fd := match s with Empty=>Some(Parked fd)|_=>None end.
Definition promote negotiated s := match s with Parked fd=>if negotiated:bool then Provisional fd else s|_=>s end.
Definition install s fd := match s with Empty|Provisional _=>Some(Selected fd)|_=>None end.
Definition usable s := match s with Provisional fd|Selected fd=>Some fd|_=>None end.
Theorem no_early_use s f t : park s f=Some t -> usable t=None /\ usable(promote false t)=None /\ usable(promote true t)=Some f.
Proof. destruct s;cbn;intro H;try discriminate;injection H as <-;auto. Qed.
Theorem one_replacement f g : install (promote true (Parked f)) g=Some(Selected g) /\ forall h,install(Selected g) h=None. Proof. split;reflexivity. Qed.
Theorem no_parked_overwrite f g : park(Parked f) g=None. Proof. reflexivity. Qed.
Open Scope string_scope.
Definition render b := match b with Owned=>"self.owned"|Protocol=>"self.protocol"|Unselected=>"!self.device"|IsNotifier=>"matches!(cmd, Cmd::Call | Cmd::ErrFd)" end.
Set Printing Width 1000.
Redirect "preboot-park" Eval vm_compute in String.concat " && " (List.map render bits).
Inductive flag := Present | Staged.
Definition accept present staged := negb present || staged.
Definition present s := match s with Empty=>false|_=>true end.
Definition staged s := match s with Provisional _=>true|_=>false end.
Lemma install_exact s f : (match install s f with Some _=>true|None=>false end)=accept(present s)(staged s).
Proof. destruct s;reflexivity. Qed.
Definition guard b := match b with Present=>"q.call.is_none()"|Staged=>"q.provisional_call" end.
Redirect "preboot-install" Eval vm_compute in (guard Present++" || "++guard Staged).

Definition err_guard b := match b with Present=>"q.error.is_none()"|Staged=>"q.provisional_error" end.
Redirect "preboot-error-install" Eval vm_compute in (err_guard Present++" || "++err_guard Staged).
(* A frontend may update its masked CALL before selecting device features.
   Do not extend replacement to ERR or to a selected attachment. *)
Definition park_again (call:bool) s fd := match s with
 | Parked _=>if call then Some(Parked fd) else None | _=>park s fd end.
Theorem latest_parked_call old fd : park_again true (Parked old) fd=Some(Parked fd) /\ usable(Parked fd)=None /\ usable(promote true (Parked fd))=Some fd. Proof. repeat split. Qed.
Theorem no_early_error_replacement s fd : park_again false s fd=park s fd. Proof. destruct s;reflexivity. Qed.
Theorem no_selected_replacement call fd old : park_again call (Selected old) fd=None. Proof. reflexivity. Qed.
Definition reject occupied call := occupied && negb call.
Theorem parked_decision fd old call : (match park_again call (Parked old) fd with None=>true|Some _=>false end)=reject true call. Proof. destruct call;reflexivity. Qed.
Inductive cond := Occupied | NotCall.
Definition conditions := [Occupied;NotCall].
Definition predicate occupied call c : bool := match c with Occupied=>occupied|NotCall=>negb call end.
Theorem reject_exact occupied call : forallb (predicate occupied call) conditions=reject occupied call. Proof. destruct occupied,call;reflexivity. Qed.
Definition condition c := match c with Occupied=>"slot.is_some()"|NotCall=>"!matches!(cmd, Cmd::Call)" end.
Redirect "preboot-reject" Eval vm_compute in String.concat " && " (List.map condition conditions).
