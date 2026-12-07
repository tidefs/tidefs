(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Strings.String.
Require Import DescriptorRepair.
(* Single and split are decided by the full-record check, not by comparing
   two displayed generation numbers. A split anywhere blocks both repairs. *)
Inductive change := Keep | Add | Block.
Definition apply_with {A} (keep add block : A) c :=
  match c with Keep => keep | Add => add | Block => block end.
Section Plan.
Context {R : Type}.
Definition effect (p : @pair R) := match p with
  | Single _ => Add | Split _ _ => Block | _ => Keep end.
Definition step (p : @pair R) (n : option nat) :=
  apply_with n (option_map S n) None (effect p).
Definition plan p q := step q (step p (Some 0)).
Definition singles (p : @pair R) := match p with Single _ => 1 | _ => 0 end.
Theorem report_blocks_iff p q : plan p q = None <-> run p q = None.
Proof. destruct p,q; cbn; intuition congruence. Qed.
Theorem report_count_exact p q n : plan p q = Some n <->
  (exists x y, run p q = Some (x,y)) /\ n = singles p + singles q.
Proof. destruct p,q; cbn; split; intros H; try discriminate;
  try (inversion H; subst; split; [eexists; eexists; reflexivity|reflexivity]);
  destruct H as [[x [y H]] ->]; congruence. Qed.
Theorem repaired_status p q x y : run p q = Some (x,y) -> plan x y = Some 0.
Proof. destruct p,q;cbn;intro H;inversion H;reflexivity. Qed.
End Plan.
(* Refine the original optional count: keep the actual ordered witnesses
   from the pair that blocks repair, never infer them from the tip. *)
Definition fold_pair {R A} (keep add:A) (block:R->R->A) (p:@pair R) :=
 match p with Empty|Mirror _=>keep | Single _=>add | Split x y=>block x y end.
Section Evidence.
Context {R:Type}.
Definition assessment := (nat + (R*R))%type.
Definition bump (a:assessment) : assessment := match a with inl n=>inl (S n) | inr w=>inr w end.
Definition assess p (a:assessment) := fold_pair a (bump a) (fun x y=>inr (x,y)) p.
Definition checked p q := assess q (assess p (inl 0)).
Definition count_only (a:assessment) := match a with inl n=>Some n | inr _=>None end.
Definition split_witness (p:@pair R) := match p with Split x y=>Some(x,y) | _=>None end.
Theorem same_plan p q : count_only (checked p q)=plan p q.
Proof. destruct p,q;reflexivity. Qed.
Theorem ordered_witness p q x y : checked p q=inr (x,y) <->
 split_witness q=Some(x,y) \/ (split_witness q=None /\ split_witness p=Some(x,y)).
Proof. destruct p,q;cbn;intuition congruence. Qed.
End Evidence.
Local Open Scope string_scope.
Definition render := fold_pair "plan" "plan.map(|n| n + 1)"
 (fun x y=>"Err(Rotation { primary: "++x++".root.stamp.generation, backup: "++y++".root.stamp.generation })").
Definition code := "match self { Self::Unused => " ++ render Empty ++
 ", Self::Single(_) => " ++ render (Single "_") ++
 ", Self::Mirror(_) => " ++ render (Mirror "_") ++
 ", Self::Rotation(primary, backup) => " ++ render (Split "primary" "backup") ++ " }".
Set Printing Width 1000.
Redirect "repair-status" Eval vm_compute in code.
