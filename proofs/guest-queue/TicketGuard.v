(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Strings.String.
From TideGuest Require Import QueueLifetime.

(* The small target expression language contains only equalities at identical
   widths and Boolean connectives. No numeric casts, overflow or indexing. *)
Inductive atom := IsServing | IsDraining | SameEpoch | SameSerial | SameHead.
Inductive expr := A (p : atom) | Both (l r : expr) | Either (l r : expr).
Definition phase_tag m := match m with Unbound => 0 | Ready => 1 | Serving _ => 2 | Draining _ => 3 | Quiet => 4 end.
Definition active_head m := match m with Serving h | Draining h => h | _ => 0 end.
Definition atom_denote q t p := match p with
| IsServing => Nat.eqb (phase_tag (mode q)) 2 | IsDraining => Nat.eqb (phase_tag (mode q)) 3
| SameEpoch => Nat.eqb (generation t) (epoch q)
| SameSerial => Nat.eqb (admission t) (serial q)
| SameHead => Nat.eqb (descriptor t) (active_head (mode q)) end.
Fixpoint denote q t x := match x with A p => atom_denote q t p
| Both l r => denote q t l && denote q t r | Either l r => denote q t l || denote q t r end.
Definition guard := Both (Either (A IsServing) (A IsDraining))
                         (Both (Both (A SameEpoch) (A SameSerial)) (A SameHead)).

Theorem guard_touch limit slots q t a : denote q t guard = true <-> legal limit slots q (Touch t a) q.
Proof. destruct q as [e s m], m; cbn [guard denote atom_denote phase_tag active_head mode epoch serial];
  split; intros H; try discriminate; try solve [inversion H];
  try (apply (proj1 (matches_spec _ _ _ _)) in H; subst; constructor);
  inversion H; subst; cbn; rewrite !Nat.eqb_refl; reflexivity. Qed.
Theorem guard_finish limit slots q t d : denote q t guard = true <-> exists q', legal limit slots q (Finish t d) q'.
Proof. rewrite guard_touch with (limit:=limit) (slots:=slots) (a:=InspectRequest). split.
  - intro H; inversion H; subst; eexists; constructor.
  - intros [? H]; inversion H; subst; constructor. Qed.

(* Trusted surface printer: these five atoms have no user-supplied names.
   The checker passes this evaluated expression, not a second hand-written
   rule, to Verus as an open specification over primitive Rust fields. *)
Open Scope string_scope.
Definition atom_text p := match p with
| IsServing => "(phase == 2)" | IsDraining => "(phase == 3)"
| SameEpoch => "(ticket_epoch == epoch)" | SameSerial => "(ticket_serial == serial)"
| SameHead => "(ticket_head == head)" end.
Fixpoint render x : string := match x with A p => atom_text p
| Both l r => "(" ++ render l ++ " && " ++ render r ++ ")"
| Either l r => "(" ++ render l ++ " || " ++ render r ++ ")" end.
