(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Lia Strings.String.
Local Open Scope N_scope.
(* The pinned file profile reports all bytes as data. It does not expose a
   physical allocation map or use zero-valued payload bytes to infer holes. *)
Inductive origin := Data | Hole.
Definition position size off origin := if off <? size then Some (match origin with Data=>off | Hole=>size end) else None.
Theorem past_end size off k : position size off k=None <-> size<=off.
Proof. unfold position; destruct (off <? size) eqn:E;[apply N.ltb_lt in E|apply N.ltb_ge in E];split;intros;try discriminate;try reflexivity;lia. Qed.
Theorem dense_data size off : off<size -> position size off Data=Some off.
Proof. unfold position;intro H;apply N.ltb_lt in H;rewrite H;reflexivity. Qed.
Theorem only_hole size off : off<size -> position size off Hole=Some size.
Proof. unfold position;intro H;apply N.ltb_lt in H;rewrite H;reflexivity. Qed.
(* Interpret the same decision tree for the proof and the storage expression. *)
Inductive atom := AtEnd | WantData.
Inductive program := NoPosition | Return (k:origin) | Branch (a:atom) (yes no:program).
Definition seek := Branch AtEnd NoPosition (Branch WantData (Return Data) (Return Hole)).
Fixpoint run p size off k := match p with NoPosition=>None | Return Data=>Some off | Return Hole=>Some size
 | Branch a y n=>if (match a with AtEnd=>size<=?off|WantData=>match k with Data=>true|Hole=>false end end)
                 then run y size off k else run n size off k end.
Theorem program_exact size off k : run seek size off k=position size off k.
Proof. unfold seek,position;cbn [run];destruct k,(size<=?off) eqn:L,(off<?size) eqn:R;try reflexivity;
  try apply N.leb_le in L;try apply N.leb_gt in L;try apply N.ltb_lt in R;try apply N.ltb_ge in R;lia. Qed.
Local Open Scope string_scope.
Definition point k := match k with Data=>"offset"|Hole=>"size" end.
Fixpoint render p := match p with NoPosition=>"None"|Return k=>"Some("++point k++")"
 | Branch a y n=>"if "++(match a with AtEnd=>"offset >= size"|WantData=>"region == FileRegion::Data" end)++" { "++render y++" } else "++(match n with Branch _ _ _=>render n|_=>"{ "++render n++" }" end) end.
Redirect "dense-seek" Eval vm_compute in render seek.
