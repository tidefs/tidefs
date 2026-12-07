(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Strings.Byte.
Import ListNotations.
(* A core refusal carries a reason, not the contents of a sparse block. Only
   a completed plan with an exact owned payload can supply bytes. *)
Inductive status := Complete | Refused (reason : nat) | Malformed.
Inductive check := Planned | Received.
Definition checks := [Planned; Received].
Definition exact n size := match size with Some k => Nat.eqb n k | None => false end.
Definition valid (want : option nat) planned actual := match want with
 | Some n => forallb (fun c => match c with Planned => Nat.eqb n planned | Received => exact n actual end) checks
 | None => false end.
Definition decide class want planned actual := match class with
 | Complete => if valid want planned actual then Complete else Malformed
 | other => other end.
Lemma valid_iff want planned actual : valid want planned actual=true <-> want=Some planned /\ actual=Some planned.
Proof. destruct want as [n|],actual as [m|];cbn [valid checks forallb exact];rewrite ?Bool.andb_true_r,?Bool.andb_false_r,?Bool.andb_true_iff,?Nat.eqb_eq;intuition congruence. Qed.
Theorem complete_iff class want planned actual : decide class want planned actual=Complete <->
 class=Complete /\ want=Some planned /\ actual=Some planned.
Proof. destruct class;cbn [decide];try (intuition discriminate);destruct (valid _ _ _) eqn:V;[apply valid_iff in V;intuition|rewrite <-valid_iff;intuition congruence]. Qed.
Definition deliver class want planned (src:option(list byte)) (dst:list byte) :=
 match decide class want planned (option_map (@length byte) src),src with Complete,Some b=>b | _,_=>dst end.
Theorem refused_keeps reason want planned src dst : decide (Refused reason) want planned (option_map (@length byte) src)=Refused reason /\ deliver (Refused reason) want planned src dst=dst.
Proof. split; reflexivity. Qed.
Theorem missing_is_not_zeros class want planned dst : deliver class want planned None dst=dst.
Proof. unfold deliver; destruct (decide _ _ _ _);reflexivity. Qed.
Theorem exact_bytes b dst : deliver Complete (Some(length b)) (length b) (Some b) dst=b.
Proof. unfold deliver;cbn [option_map]; assert (C: decide Complete (Some(length b)) (length b) (Some(length b))=Complete) by (apply complete_iff;auto);now rewrite C. Qed.

(* Transferring the right number of bytes from the wrong request is also a
   failed read. A refusal keeps its original reason regardless of its payload. *)
Definition bind_payload class (is_read same_range:bool) want planned actual :=
 match class with Complete=>if is_read && same_range then decide class want planned actual else Malformed | other=>other end.
Theorem bound_exact class op range want planned actual : bind_payload class op range want planned actual=Complete <->
 class=Complete /\ op=true /\ range=true /\ want=Some planned /\ actual=Some planned.
Proof. destruct class,op,range;cbn [bind_payload andb];try rewrite complete_iff;intuition congruence. Qed.
Definition copy class op range want planned src (dst:list byte) :=
 match bind_payload class op range want planned (option_map (@length byte) src),src with Complete,Some b=>b|_,_=>dst end.
Theorem no_partial class op range want planned src dst :
 (class<>Complete \/ op=false \/ range=false \/ want<>Some planned \/ option_map (@length byte) src<>Some planned) -> copy class op range want planned src dst=dst.
Proof. intro H;unfold copy;destruct (bind_payload _ _ _ _ _ _) eqn:E;try reflexivity;apply bound_exact in E;intuition congruence. Qed.

Theorem bound_refusal reason op range want planned actual :
 bind_payload (Refused reason) op range want planned actual=Refused reason.
Proof. reflexivity. Qed.
Theorem bound_delivery b dst : copy Complete true true (Some (length b)) (length b) (Some b) dst=b.
Proof. unfold copy; cbn [option_map]. assert (C:bind_payload Complete true true (Some(length b)) (length b) (Some(length b))=Complete) by (apply bound_exact;auto). now rewrite C. Qed.
