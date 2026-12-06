(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Lia.
Local Open Scope N_scope.
(* A window in one runtime's append-only transition log. Epochs identify
   intervals between resumes; positions are assigned in append order. *)
Definition window := option (N*N).
Definition start (s:window) epoch := match s with
 | Some (saved,first)=>if saved=?epoch then Some first else None | None=>None end.
Definition issue (s:window) epoch pos : window :=
 Some (epoch, match start s epoch with Some first=>first | None=>pos end).
Definition live s epoch pos := match start s epoch with Some first=>first<=?pos | None=>false end.
Definition finish (committed:bool) (s:window) : window := if committed then None else s.
Theorem live_exact s epoch pos : live s epoch pos=true <->
 exists first,s=Some(epoch,first) /\ first<=pos.
Proof. unfold live,start;destruct s as [[e f]|];simpl.
 - destruct (N.eqb_spec e epoch);subst;[rewrite N.leb_le|];split;intro H;
   try discriminate;try (exists f;auto);destruct H as [? [E ?]];inversion E;congruence.
 - split;[discriminate|intros [? [E _]];discriminate]. Qed.
Theorem new_epoch_excludes_old s before after first old :
 before<>after -> start s before=Some first -> live s after old=false.
Proof. destruct s as [[e f]|];unfold live,start;[|discriminate].
 destruct (N.eqb_spec e before),(N.eqb_spec e after);intuition congruence. Qed.
Theorem issue_preserves_peers s epoch pos old : live s epoch old=true ->
 live (issue s epoch pos) epoch old=true.
Proof. unfold live,issue,start. destruct s as [[e f]|];[|discriminate].
 destruct (e=?epoch);[rewrite N.eqb_refl;auto|discriminate]. Qed.
Theorem new_window s epoch pos older : start s epoch=None -> older<pos ->
 live (issue s epoch pos) epoch pos=true /\ live (issue s epoch pos) epoch older=false.
Proof. intros E H. unfold issue;rewrite E;unfold live,start;rewrite N.eqb_refl,N.leb_refl;
 split;auto;apply N.leb_gt;lia. Qed.
Theorem commit_consumes s epoch pos : live (finish true s) epoch pos=false.
Proof. reflexivity. Qed.
Theorem refusal_preserves s : finish false s=s.
Proof. reflexivity. Qed.

(* Effects on the window at append time; only a new epoch needs a new start. *)
Inductive event := Prepare | Commit | Refuse.
Inductive change := Keep | Begin | EndWindow.
Definition action ev (current:bool) := match ev with
 | Prepare=>if current then Keep else Begin | Commit=>EndWindow | Refuse=>Keep end.
Definition append s epoch pos ev := match action ev (match start s epoch with Some _=>true|None=>false end) with
 | Keep=>s | Begin=>Some(epoch,pos) | EndWindow=>None end.
Lemma append_exact s epoch pos ev : append s epoch pos ev=match ev with
 | Prepare=>issue s epoch pos | Commit=>finish true s | Refuse=>finish false s end.
Proof. unfold append,issue,start;destruct ev,s as [[saved first]|];simpl;try reflexivity.
 destruct (N.eqb_spec saved epoch);congruence. Qed.
