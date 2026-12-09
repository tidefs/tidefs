(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.
Require Import RootPublication.

(* Each successful side read returns the even and odd sectors on that
   side. On any incomplete read use the original exact read path. *)
Definition collect_sides {A : Type} (primary backup : option (A * A)) exact :=
  match primary, backup with
  | Some (pe, po), Some (be, bo) => ((pe, be), (po, bo))
  | _, _ => exact
  end.

Theorem complete_side_reads_preserve_pair_order {A : Type} (pe po be bo : A) exact :
  collect_sides (Some (pe, po)) (Some (be, bo)) exact = ((pe, be), (po, bo)).
Proof. reflexivity. Qed.

Theorem incomplete_side_read_uses_exact_path {A : Type} (primary backup : option (A * A)) exact :
  primary = None \/ backup = None -> collect_sides primary backup exact = exact.
Proof. destruct primary as [[pe po]|], backup as [[be bo]|]; simpl; intuition discriminate. Qed.
(* Inputs are independent observations after sector decoding. Equality below
   compares complete validated records, not just their generation numbers. *)
Inductive shape := Empty | Bad | Good.
Inductive decision := Unused | LeftOnly | RightOnly | Mirrored | Rotation | NoWitness | Conflict.
Inductive test := Identical | BackupTwoAhead.
Inductive rule := Yield (k:decision) | Branch (t:test) (yes no:rule).
Definition policy x y := match x,y with
| Empty,Empty=>Yield Unused
| Good,Good=>Branch Identical (Yield Mirrored) (Branch BackupTwoAhead (Yield Rotation) (Yield Conflict))
| Good,_=>Yield LeftOnly | _,Good=>Yield RightOnly | _,_=>Yield NoWitness end.
Fixpoint run ask t := match t with Yield k=>k | Branch q a b=>if ask q:bool then run ask a else run ask b end.
Section Observations.
Variable A:Type. Variable eqd:forall x y:A,{x=y}+{x<>y}. Variable gen:A->nat.
Inductive slot := BlankSlot | DamagedSlot | Present (r:A).
Definition form s := match s with BlankSlot=>Empty|DamagedSlot=>Bad|Present _=>Good end.
Definition choose a b := run (fun t=>match a,b with Present x,Present y=>match t with
| Identical=>if eqd x y then true else false | BackupTwoAhead=>Nat.eqb (gen x+2) (gen y) end
| _,_=>false end) (policy (form a) (form b)).
Theorem unwitnessed_exact a b : choose a b=NoWitness <->
 (a=BlankSlot /\ b=DamagedSlot) \/ (a=DamagedSlot /\ b=BlankSlot) \/ (a=DamagedSlot /\ b=DamagedSlot).
Proof. destruct a,b;cbn;try intuition congruence. destruct (eqd r r0),(Nat.eqb (gen r+2) (gen r0));intuition congruence. Qed.
Theorem mirror_exact a b : choose a b=Mirrored <-> exists r,a=Present r /\ b=Present r.
Proof. destruct a,b;cbn;split;intros H;try discriminate;try solve [lazymatch type of H with ex _ => destruct H as [? [? ?]];congruence end].
 - destruct (eqd r r0);[subst;eauto|destruct (Nat.eqb (gen r+2) (gen r0)) in H;discriminate].
 - destruct H as [v [[= ->] [= ->]]];destruct (eqd v v);congruence. Qed.
Theorem rotation_exact x y : choose (Present x) (Present y)=Rotation <-> gen x+2=gen y.
Proof. cbn;destruct (eqd x y) as [->|N];[split;[discriminate|lia]|]. destruct (Nat.eqb_spec (gen x+2) (gen y));intuition congruence. Qed.
(* Relate successful concrete decisions to the generation-level publication
   model. A full record comparison may refuse conflicting same-generation
   records that cannot be distinguished by that coarser model. *)
Definition observation s := match s with BlankSlot=>Blank | DamagedSlot=>Damaged | Present r=>Valid (gen r) end.
Definition latest a b := match choose a b with
 | Unused=>Some 0 | LeftOnly|Mirrored=>Some (generation (observation a))
 | RightOnly|Rotation=>Some (generation (observation b)) | _=>None end.
Theorem accepted_pair_refines a b n : latest a b=Some n ->
 candidate (fun c=>match c with Primary=>observation a|Backup=>observation b end)=Some n.
Proof.
 unfold latest, choose, candidate. destruct a as [| |x],b as [| |y];cbn;try discriminate;try tauto.
 destruct (eqd x y) as [->|N].
 - rewrite Nat.eqb_refl,Nat.max_id;auto.
 - destruct (Nat.eqb_spec (gen x+2) (gen y)) as [E|D];[|discriminate].
   rewrite Bool.orb_true_r,Nat.max_r by lia;tauto.
Qed.
End Observations.
(* Explicit first-use cuts in the existing backup-first publication model. *)
Theorem first_pair_cut t : select (publish empty 1 t) = match t with AtBackup Unchanged|AtBackup Zeroed|AtBackup Torn=>None|_=>Some 1 end.
Proof. destruct t as [[]|[]|];reflexivity. Qed.
Theorem second_pair_cut t : select (publish (publish empty 1 Acknowledged) 2 t) = match t with
 |AtBackup Unchanged|AtBackup Zeroed=>Some 1 |AtBackup Torn=>None | _=>Some 2 end.
Proof. destruct t as [[]|[]|];reflexivity. Qed.
