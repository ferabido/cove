// A smoke test of the Gitea Go SDK against ferabido-cove (E09.5): the calls the SDK makes for the operations
// the API implements. Usage: api-sdk URL TOKEN. Exits non-zero on the first failure.
package main

import (
	"encoding/base64"
	"fmt"
	"os"

	"code.gitea.io/sdk/gitea"
)

func check(what string, err error) {
	if err != nil {
		fmt.Fprintf(os.Stderr, "FAIL %s: %v\n", what, err)
		os.Exit(1)
	}
	fmt.Println("ok  ", what)
}

func main() {
	if len(os.Args) != 3 {
		fmt.Fprintln(os.Stderr, "usage: api-sdk URL TOKEN")
		os.Exit(2)
	}
	client, err := gitea.NewClient(os.Args[1], gitea.SetToken(os.Args[2]))
	check("connect (GET /version)", err)

	me, _, err := client.GetMyUserInfo()
	check("GET /user", err)

	repo, _, err := client.CreateRepo(gitea.CreateRepoOption{Name: "sdk-smoke", Private: true, AutoInit: true})
	check("POST /user/repos", err)
	if repo.FullName != me.UserName+"/sdk-smoke" {
		check("full name", fmt.Errorf("got %q", repo.FullName))
	}

	repos, _, err := client.ListMyRepos(gitea.ListReposOptions{})
	check("GET /user/repos", err)
	if len(repos) == 0 {
		check("list", fmt.Errorf("the new repository is not listed"))
	}

	_, _, err = client.GetRepo(me.UserName, "sdk-smoke")
	check("GET /repos/{owner}/{repo}", err)

	_, _, err = client.CreateFile(me.UserName, "sdk-smoke", "docs/a.txt", gitea.CreateFileOptions{
		FileOptions: gitea.FileOptions{Message: "Add a.txt"},
		Content:     base64.StdEncoding.EncodeToString([]byte("hello\n")),
	})
	check("POST /repos/{owner}/{repo}/contents/{filepath}", err)

	data, _, err := client.GetFile(me.UserName, "sdk-smoke", "main", "docs/a.txt")
	check("GET /repos/{owner}/{repo}/raw/{filepath}", err)
	if string(data) != "hello\n" {
		check("file content", fmt.Errorf("got %q", data))
	}

	branches, _, err := client.ListRepoBranches(me.UserName, "sdk-smoke", gitea.ListRepoBranchesOptions{})
	check("GET /repos/{owner}/{repo}/branches", err)
	if len(branches) != 1 {
		check("branches", fmt.Errorf("got %d", len(branches)))
	}

	commits, _, err := client.ListRepoCommits(me.UserName, "sdk-smoke", gitea.ListCommitOptions{})
	check("GET /repos/{owner}/{repo}/commits", err)
	if len(commits) != 2 {
		check("commits", fmt.Errorf("got %d", len(commits)))
	}

	issue, _, err := client.CreateIssue(me.UserName, "sdk-smoke", gitea.CreateIssueOption{Title: "From the SDK", Body: "details"})
	check("POST /repos/{owner}/{repo}/issues", err)
	_, _, err = client.CreateIssueComment(me.UserName, "sdk-smoke", issue.Index, gitea.CreateIssueCommentOption{Body: "a comment"})
	check("POST /repos/{owner}/{repo}/issues/{index}/comments", err)
	comments, _, err := client.ListIssueComments(me.UserName, "sdk-smoke", issue.Index, gitea.ListIssueCommentOptions{})
	check("GET /repos/{owner}/{repo}/issues/{index}/comments", err)
	if len(comments) != 1 {
		check("comments", fmt.Errorf("got %d", len(comments)))
	}
	_, _, err = client.CreateStatus(me.UserName, "sdk-smoke", commits[0].SHA, gitea.CreateStatusOption{State: gitea.StatusSuccess, Context: "sdk/smoke"})
	check("POST /repos/{owner}/{repo}/statuses/{sha}", err)
	combined, _, err := client.GetCombinedStatus(me.UserName, "sdk-smoke", commits[0].SHA)
	check("GET /repos/{owner}/{repo}/commits/{ref}/status", err)
	if combined.State != gitea.StatusSuccess {
		check("combined status", fmt.Errorf("got %q", combined.State))
	}
	hook, _, err := client.CreateRepoHook(me.UserName, "sdk-smoke", gitea.CreateHookOption{
		Type:   gitea.HookTypeGitea,
		Config: map[string]string{"url": "http://hooks.example.org/hook", "content_type": "json"},
		Events: []string{"push"},
		Active: true,
	})
	check("POST /repos/{owner}/{repo}/hooks", err)
	_, err = client.DeleteRepoHook(me.UserName, "sdk-smoke", hook.ID)
	check("DELETE /repos/{owner}/{repo}/hooks/{id}", err)

	_, err = client.DeleteRepo(me.UserName, "sdk-smoke")
	check("DELETE /repos/{owner}/{repo}", err)
}
