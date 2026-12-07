(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Strings.String.
Import ListNotations.
Require RootPublication.
Import RootPublication.

(* store confirms one copy only after write, sync and exact readback. Its
   result is an input: neither volatile caches nor media are modeled here. *)
Definition two_with {A} (confirm:copy->A->A) (ack:A) :=
 confirm Backup (confirm Primary ack).
Section Receipt.
Context {Stamp Error:Type} (old:option Stamp) (attempted:Stamp)
 (store:copy->option Error).
Inductive reply := Unconfirmed (c:copy) (cause:Error) | Ack (s:Stamp).
Definition complete := two_with (fun c next=>match store c with
 | Some e=>(Unconfirmed c e,old,true) | None=>next end)
 (Ack attempted,Some attempted,false).
Definition attempts := if store Backup then [Backup] else [Backup;Primary].
Theorem ack_exact : complete=(Ack attempted,Some attempted,false) <->
 store Backup=None /\ store Primary=None.
Proof. unfold complete,two_with;destruct (store Backup),(store Primary);intuition congruence. Qed.
Theorem backup_cut e : store Backup=Some e ->
 complete=(Unconfirmed Backup e,old,true) /\ attempts=[Backup].
Proof. unfold complete,two_with,attempts;now intros ->. Qed.
Theorem primary_cut e : store Backup=None -> store Primary=Some e ->
 complete=(Unconfirmed Primary e,old,true) /\ attempts=[Backup;Primary].
Proof. unfold complete,two_with,attempts;now intros -> ->. Qed.
End Receipt.
Local Open Scope string_scope.
Definition code := "{ " ++ two_with (fun c next=>
 (match c with Backup=>"confirm(backup, true)?; " | Primary=>"confirm(offset, false)?; " end) ++ next)
 "self.head = Some((stamp, roots)); self.fenced = false; Ok(stamp)" ++ " }".
Redirect "publish-copies" Eval vm_compute in code.
