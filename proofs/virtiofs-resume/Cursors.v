(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Lia Strings.String List.
Import ListNotations.
Local Open Scope N_scope.
Inductive queue := Requests | Hiprio.
Record bases := B { requests:N; hiprio:N }.
Definition saved q s := match q with Requests=>requests s | Hiprio=>hiprio s end.
Definition store q s next := match q with Requests=>B next (hiprio s) | Hiprio=>B (requests s) next end.
Definition other q := match q with Requests=>Hiprio | Hiprio=>Requests end.
Definition advance base retired := (base+retired) mod 65536.
(* A lower binding refuses mismatched used indices before invoking any service.
   None is a binding error; it is not permission to re-enter a fenced session. *)
Definition drain used retired clean base :=
 if (base =? used) && clean then Some (advance base retired) else None.
Definition resume q s run := match run (saved q s) with
 | Some next=>(store q s next,Some next) | None=>(s,None) end.
Theorem other_queue_unchanged q s run : saved (other q) (fst (resume q s run))=saved (other q) s.
Proof. unfold resume;destruct(run _),q;reflexivity. Qed.
Theorem failed_stop_preserves_bases q s run : snd(resume q s run)=None -> fst(resume q s run)=s.
Proof. unfold resume;destruct(run _);simpl;congruence. Qed.
Theorem next_pass_uses_stop q s run next : snd(resume q s run)=Some next -> saved q (fst(resume q s run))=next.
Proof. unfold resume;destruct(run _) as [n|];cbn;[|discriminate];intros H;inversion H;destruct q;reflexivity. Qed.
Theorem stale_base_refused q s used retired clean : used<>saved q s -> resume q s (drain used retired clean)=(s,None).
Proof. unfold resume,drain;intro H. assert (saved q s <> used) as D by congruence. now rewrite (proj2 (N.eqb_neq _ _) D). Qed.
(* For every bounded, nonempty turn the previous base differs from the new
   one, including when a 16-bit index wraps. This is not a generation tag. *)
Lemma advance_changes base k : base<65536 -> 0<k<=128 -> advance base k <> base.
Proof.
 intros B K;unfold advance;destruct (N.lt_ge_cases (base+k) 65536) as [L|L].
 - rewrite N.mod_small by exact L;lia.
 - replace (base+k) with ((base+k-65536)+1*65536) by lia.
   rewrite N.Div0.mod_add. rewrite N.mod_small by lia. lia.
Qed.
Theorem previous_base_rejected q s k k' clean : saved q s<65536 -> 0<k<=128 ->
 let s' := fst(resume q s (drain (saved q s) k true)) in
 resume q s' (drain (saved q s) k' clean)=(s',None).
Proof.
 intros B K s'. apply stale_base_refused.
 assert (H:saved q s'=advance (saved q s) k).
 { unfold s';apply next_pass_uses_stop. unfold resume,drain;rewrite N.eqb_refl;reflexivity. }
 rewrite H; pose proof (advance_changes _ _ B K);congruence.
Qed.
(* Lower the two operations in the order checked by resume. The Rust `?`
   takes the None/Err branch without executing the second operation. *)
Inductive action := RunSaved | CommitStop.
Definition program := [RunSaved; CommitStop].
Fixpoint execute q s (run:N->option N) last ops : bases * option N := match ops with
 | []=>(s,last)
 | RunSaved::t=>match run (saved q s) with Some next=>execute q s run (Some next) t | None=>(s,None) end
 | CommitStop::t=>match last with Some next=>execute q (store q s next) run last t | None=>(s,None) end end.
Theorem program_exact q s run : execute q s run None program=resume q s run.
Proof. unfold resume;cbn [program execute];destruct (run _);reflexivity. Qed.
Open Scope string_scope.
Definition token a := match a with RunSaved=>"let next = run(*saved)?;" | CommitStop=>"*saved = next;" end.
Redirect "resume" Eval vm_compute in ("{ " ++ String.concat " " (List.map token program) ++ " Ok(next) }").
