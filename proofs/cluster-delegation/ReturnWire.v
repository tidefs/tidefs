(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Strings.Ascii.
Import ListNotations.

Inductive field := Prologue | Pool | Peer | Incarnation | Correlation | Term | Configuration | Dataset | Serial.
Definition layout := [Prologue; Pool; Peer; Incarnation; Correlation; Term; Configuration; Dataset; Serial].
(* TDRP, 1.0, Returned (0x0103), flags=0, 84-byte header, 24-byte body. *)
Definition prefix := [84;68;82;80;1;0;0;0;3;1;0;0;84;0;0;0;24;0;0;0].
Definition width f := match f with Prologue => length prefix | Pool | Peer | Dataset => 16 | _ => 8 end.
Definition binding := field -> list ascii.
Definition octets (b:binding) f := match f with Prologue => map ascii_of_nat prefix | _ => b f end.
Definition shaped b := forall f, length (octets b f) = width f.
Definition image b := flat_map (octets b) layout.

Lemma same_segments {A:Type} (fs:list field) (x y:field -> list A) :
 (forall f, length (x f) = length (y f)) -> flat_map x fs = flat_map y fs ->
 forall f, In f fs -> x f = y f.
Proof. intros Len. induction fs as [|a fs IH]; simpl; [tauto|]. intros E.
 assert (x a = y a) as H.
 { pose proof (f_equal (firstn (length (x a))) E) as P.
   rewrite !firstn_app, Nat.sub_diag, firstn_all, Len, Nat.sub_diag, firstn_all in P.
   now rewrite !app_nil_r in P. }
 rewrite H in E. apply app_inv_head in E. intros f [<-|I]; auto. Qed.

Definition qualifies (pin leaf wire:list ascii) b := pin = leaf /\ image b = wire.
Theorem qualified_return_exact pin leaf sent expected : shaped sent -> shaped expected ->
 qualifies pin leaf (image sent) expected ->
 pin = leaf /\ forall f, octets expected f = octets sent f.
Proof. intros S E [P W]. split; auto. intros f; apply (same_segments layout); auto.
 - intro k; now rewrite E, S.
 - destruct f; simpl; tauto.
Qed.
Example return_bytes : fold_right Nat.add 0 (map width layout) = 108. Proof. reflexivity. Qed.
