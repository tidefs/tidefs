(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Row_run
let row n = Printf.sprintf "generic/%03d" n
let ids ns = String.concat " " (List.map row ns)
let line = function Ran ns -> "Ran: " ^ ids ns | NotRun ns -> "Not run: " ^ ids ns
  | Interrupted -> "Interrupted!" | Failures ns -> "Failures: " ^ ids ns
  | PassedAll n -> Printf.sprintf "Passed all %d tests" n
  | FailedOf (bad,n) -> Printf.sprintf "Failed %d of %d tests" bad n
let () =
  let script = Sys.argv.(1) in
  let check records =
    let out = open_out "check.log" in
    Printf.fprintf out "\ndate\n";
    List.iter (fun r -> output_string out (line r); output_char out '\n') records;
    close_out out;
    List.iter (fun (mode,rc,predicate) ->
      let _,status = Unix.waitpid [] (Unix.create_process "awk"
        [|"awk";"-v";"row=generic/002";"-v";"expect=" ^ mode;"-f";script;"check.log"|]
        Unix.stdin Unix.stdout Unix.stderr) in
      if status <> Unix.WEXITED (if predicate 2 rc records then 0 else 1) then
        failwith ("awk disagrees with model: " ^ String.concat "; " (List.map line records)))
      ["",0,accepts; "skip",0,accepts_skip; "fail",1,accepts_failure] in
  let cases = List.concat_map (fun n -> List.map (fun v -> n,v) [Passed;Skipped;Failed]) [2;20] in
  List.iter (fun stop ->
    check (summary stop []);
    List.iter (fun a -> check (summary stop [a]);
      List.iter (fun b -> check (summary stop [a;b])) cases) cases) [false;true];
  let pass = summary false [2,Passed] in
  List.iter check [List.rev pass; pass @ pass; [Ran [2]]; [PassedAll 1]; pass @ [Interrupted];
    [Ran [2]; NotRun [20]; PassedAll 1]; [Ran [20]; NotRun [2]; PassedAll 1];
    [Ran [2]; Failures [20]; FailedOf (1,1)]; [Ran [2]; Failures [2]; FailedOf (1,2)]]

let () =
  let serial = open_out "serial.log" and expected = open_out "expected.tsv" in
  let label = function Good -> "pass" | Skip -> "skip" | Unsupported -> "unsupported"
    | Blocked -> "blocked" | Failure -> "fail" in
  let write k v = let name = String.uppercase_ascii (label v) in
    Printf.fprintf serial "TIDEFS-ROW %s: %s%s\r\n" name (row k)
      (if v=Good then "" else " -- detail") in
  output_string serial "PASS: generic/999\nnoise TIDEFS-ROW PASS: generic/998\n";
  output_string serial "TIDEFS-ROW PASS: generic/997 -- misleading text\n";
  let choices = [Good; Skip; Unsupported; Blocked; Failure] and next = ref 1 in
  List.iter (fun a -> List.iter (fun b ->
    let k = !next in incr next;
    List.iter (write k) [a;b];
    match reported k [k,a;k,b] with
    | Some v -> Printf.fprintf expected "%s\t%s\t%s\n" (row k) (label v)
        (if v=Good then "" else "detail")
    | None -> failwith "missing reported row") choices) choices;
  close_out serial; close_out expected
