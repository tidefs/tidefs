(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One optional root-directory edit in the same cut as at most two
   exact body grants. Abstract credits persist until fenced or selected. *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Inductive Phase := Open | Sealed | Selected | Fenced.
Record Cut := { phase : Phase; name : option nat; bodies : list nat }.
Section Credits.
Variables floor name_cost body_cost available : nat.
Definition charge (n : option nat) (bs : list nat) := floor +
  (match n with Some _ => name_cost | None => 0 end) + length bs * body_cost.
Definition funded cut := charge (name cut) (bodies cut) <= available.
Inductive Step : Cut -> Cut -> Prop :=
| reserve_name leaf bs : charge (Some leaf) bs <= available ->
    Step {| phase := Open; name := None; bodies := bs |}
         {| phase := Open; name := Some leaf; bodies := bs |}
| reserve_body n bs b : length bs < 2 -> ~ In b bs -> charge n (b :: bs) <= available ->
    Step {| phase := Open; name := n; bodies := bs |}
         {| phase := Open; name := n; bodies := b :: bs |}
| seal n bs : Step {| phase := Open; name := n; bodies := bs |}
                  {| phase := Sealed; name := n; bodies := bs |}
| select n bs : Step {| phase := Sealed; name := n; bodies := bs |}
                    {| phase := Selected; name := n; bodies := bs |}
| fence n bs : Step {| phase := Sealed; name := n; bodies := bs |}
                   {| phase := Fenced; name := n; bodies := bs |}.

Theorem credit_and_bounds : forall old next,
  funded old -> length (bodies old) <= 2 -> Step old next ->
  funded next /\ length (bodies next) <= 2.
Proof. unfold funded; intros old next G B S; destruct S; cbn in *; split; try assumption; lia. Qed.

Theorem sealed_never_recruits : forall old next,
  phase old = Sealed -> Step old next -> name next = name old /\ bodies next = bodies old.
Proof. intros old next P S; destruct S; cbn in *; try discriminate; auto. Qed.

(* Evidence is one exact normal selector for the complete closure, not
   independently checked membership of the directory or any one body. *)
Definition recover (old : (option nat * list nat)) (cut : Cut) (normal : bool) :=
  if normal then (name cut, bodies cut) else old.

Theorem complete_recovery : forall old cut x,
  recover old cut x = old \/ recover old cut x = (name cut, bodies cut).
Proof. destruct x; auto. Qed.
End Credits.
